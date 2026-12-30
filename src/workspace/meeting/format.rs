//! 会议模式纯 `.md` 落盘与回读格式：
//! - 纪要区（用户手写）与逐字稿区（`<!-- plume:transcript:start -->` .. `<!-- plume:transcript:end -->`）
//!   同存于一篇标准 Markdown 文档，退出会议模式后完全可读、可搜索、可导出 HTML/PDF/Word；
//! - 支持自动维护会议 YAML frontmatter（`type: meeting` / `date` / `duration` / `speakers`）与可选 `<audio>` 卡片；
//! - 提供人工改错字差异词提取（实时回灌 `tinyasr` 热词）与按句边界拆分工具函数。

use crate::asr::engine::MeetingTrack;
use crate::workspace::meeting::state::{StreamReveal, TranscriptEntry};

pub const TRANSCRIPT_START: &str = "<!-- plume:transcript:start -->";
pub const TRANSCRIPT_END: &str = "<!-- plume:transcript:end -->";

/// 将秒数格式化为 `MM:SS`（满 1 小时为 `HH:MM:SS`）。
pub fn format_timestamp(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// 解析 `MM:SS` 或 `HH:MM:SS` 为秒数。
pub fn parse_timestamp(raw: &str) -> Option<u64> {
    let parts: Vec<u64> = raw
        .trim()
        .split(':')
        .map(|p| p.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    match parts.as_slice() {
        [m, s] if *s < 60 => Some(m * 60 + s),
        [h, m, s] if *m < 60 && *s < 60 => Some(h * 3600 + m * 60 + s),
        _ => None,
    }
}

/// 将单条逐字稿格式化为标准 Markdown 引用行（便于引用到左侧纪要或落盘逐字稿区）。
pub fn format_entry_markdown(entry: &TranscriptEntry) -> String {
    let ts = format_timestamp(entry.start_secs);
    let star = if entry.starred { "⭐ " } else { "" };
    let clean_text = entry.text.replace('\r', "").replace('\n', " ");
    format!("> {star}**[{ts}] {}**：{clean_text}", entry.speaker.trim())
}

/// 生成完整的逐字稿注释分区文本。
pub fn render_transcript_section(heading: &str, entries: &[TranscriptEntry]) -> String {
    let mut out = String::new();
    out.push_str(TRANSCRIPT_START);
    out.push('\n');
    out.push_str("## ");
    out.push_str(heading);
    out.push_str("\n\n");
    for (ix, entry) in entries.iter().enumerate() {
        if ix > 0 {
            out.push_str("\n>\n");
        }
        out.push_str(&format_entry_markdown(entry));
    }
    if !entries.is_empty() {
        out.push('\n');
    }
    out.push_str(TRANSCRIPT_END);
    out
}

/// 从已有会议 Markdown 文档回读逐字稿条目与可选 `<audio>` 路径（便于再次打开旧会议继续整理或续录）。
pub fn parse_meeting_document(
    md: &str,
    local_default_speaker: &str,
) -> (Vec<TranscriptEntry>, Option<String>) {
    let audio_src = extract_audio_src_from_doc(md);
    let Some(start) = md.find(TRANSCRIPT_START) else {
        return (Vec::new(), audio_src);
    };
    let after_start = &md[start + TRANSCRIPT_START.len()..];
    let body = match after_start.find(TRANSCRIPT_END) {
        Some(end) => &after_start[..end],
        None => after_start,
    };

    let mut entries = Vec::new();
    let mut next_id = 1u64;
    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        let Some(rest) = trimmed.strip_prefix('>') else {
            continue;
        };
        let mut line = rest.trim();
        if line.is_empty() {
            continue;
        }
        let starred = if let Some(after_star) = line.strip_prefix("⭐") {
            line = after_star.trim();
            true
        } else {
            false
        };
        // 期望格式：**[MM:SS] 说话人**：正文  （兼容中英文冒号）
        let Some(after_bold) = line.strip_prefix("**[") else {
            continue;
        };
        let Some(close_bracket) = after_bold.find(']') else {
            continue;
        };
        let ts_str = &after_bold[..close_bracket];
        let Some(start_secs) = parse_timestamp(ts_str) else {
            continue;
        };
        let after_ts = after_bold[close_bracket + 1..].trim_start();
        let Some(bold_end) = after_ts.find("**") else {
            continue;
        };
        let speaker = after_ts[..bold_end].trim().to_string();
        let mut text = after_ts[bold_end + 2..].trim_start();
        if let Some(t) = text.strip_prefix('：').or_else(|| text.strip_prefix(':')) {
            text = t.trim_start();
        }
        if speaker.is_empty() && text.is_empty() {
            continue;
        }
        let track = if speaker == local_default_speaker || speaker == "我" || speaker == "Me" {
            MeetingTrack::LocalMic
        } else {
            MeetingTrack::RemoteLoopback
        };
        let text_str = text.to_string();
        entries.push(TranscriptEntry {
            id: next_id,
            track,
            speaker,
            speaker_locked: true,
            start_secs,
            reveal: StreamReveal::settled(text_str.clone()),
            text: text_str,
            starred,
            edited: false,
            animate_enter: false,
        });
        next_id += 1;
    }

    (entries, audio_src)
}

fn extract_audio_src_from_doc(md: &str) -> Option<String> {
    for line in md.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("<audio")
            && let Some(src) = crate::markdown::richtext::extract_video_src(line)
        {
            return Some(src);
        }
    }
    None
}

/// 剥离文档中原有的 `<!-- plume:transcript:start --> ... <!-- plume:transcript:end -->` 区间，保留纯手写纪要正文。
pub fn strip_transcript_section(md: &str) -> String {
    let Some(start) = md.find(TRANSCRIPT_START) else {
        return md.to_string();
    };
    let after = &md[start + TRANSCRIPT_START.len()..];
    let end_abs = match after.find(TRANSCRIPT_END) {
        Some(rel) => start + TRANSCRIPT_START.len() + rel + TRANSCRIPT_END.len(),
        None => md.len(),
    };
    let before = md[..start].trim_end();
    let tail = md[end_abs..].trim_start_matches(['\r', '\n']);
    if tail.is_empty() {
        format!("{before}\n")
    } else if before.is_empty() {
        tail.to_string()
    } else {
        format!("{before}\n\n{tail}")
    }
}

/// 将右侧逐字稿、会议元信息与可选录音卡片幂等地合并回整篇 Markdown 文档，不破坏左侧手写纪要。
pub fn merge_meeting_into_markdown(
    current_md: &str,
    transcript_heading: &str,
    entries: &[TranscriptEntry],
    audio_src: Option<&str>,
    duration_secs: u64,
    date_str: &str,
    speakers: &[String],
) -> String {
    let normalized = current_md.replace("\r\n", "\n");
    let (mut doc_without_transcript, existing_yaml) = split_frontmatter(&normalized);
    doc_without_transcript = strip_transcript_section(&doc_without_transcript);

    // 1. 更新或构建轻量 YAML frontmatter（保留用户自己写的额外字段）
    let yaml = upsert_meeting_frontmatter(existing_yaml.as_deref(), date_str, duration_secs, speakers);

    // 2. 若用户启用了「同时保存录音」且尚无对应 `<audio>` 卡片，插入到首个一级标题之后（或正文最前）
    if let Some(src) = audio_src.filter(|s| !s.trim().is_empty()) {
        let tag = crate::markdown::richtext::audio_html(src);
        if !doc_without_transcript.contains(src.trim()) {
            doc_without_transcript = insert_audio_card(&doc_without_transcript, &tag);
        }
    }

    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(yaml.trim_end());
    out.push_str("\n---\n\n");

    let notes_trimmed = doc_without_transcript.trim();
    if !notes_trimmed.is_empty() {
        out.push_str(notes_trimmed);
        out.push_str("\n\n");
    }

    if !entries.is_empty() {
        out.push_str(&render_transcript_section(transcript_heading, entries));
        out.push('\n');
    }

    out
}

fn split_frontmatter(md: &str) -> (String, Option<String>) {
    let trimmed = md.trim_start_matches('\u{feff}');
    if let Some(rest) = trimmed.strip_prefix("---\n")
        && let Some(end) = rest.find("\n---")
    {
        let yaml = rest[..end].to_string();
        let after = &rest[end + 4..];
        let body = after.strip_prefix('\n').unwrap_or(after).trim_start_matches('\n');
        return (body.to_string(), Some(yaml));
    }
    (trimmed.to_string(), None)
}

fn upsert_meeting_frontmatter(
    existing: Option<&str>,
    date_str: &str,
    duration_secs: u64,
    speakers: &[String],
) -> String {
    let dur = format_timestamp(duration_secs);
    let spk_list = speakers
        .iter()
        .map(|s| s.replace([',', '[', ']'], " ").trim().to_string())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ");

    let mut lines: Vec<String> = existing
        .map(|y| y.lines().map(str::to_string).collect())
        .unwrap_or_default();

    fn set_key(lines: &mut Vec<String>, key: &str, val: String) {
        let prefix = format!("{key}:");
        if let Some(slot) = lines.iter_mut().find(|l| l.trim_start().starts_with(&prefix)) {
            *slot = format!("{key}: {val}");
        } else {
            lines.push(format!("{key}: {val}"));
        }
    }

    set_key(&mut lines, "type", "meeting".into());
    if !date_str.is_empty() && !lines.iter().any(|l| l.trim_start().starts_with("date:")) {
        lines.push(format!("date: {date_str}"));
    }
    if duration_secs > 0 {
        set_key(&mut lines, "duration", dur);
    }
    if !spk_list.is_empty() {
        set_key(&mut lines, "speakers", format!("[{spk_list}]"));
    }

    lines.join("\n")
}

fn insert_audio_card(body: &str, audio_tag: &str) -> String {
    let mut lines: Vec<&str> = body.lines().collect();
    // 插在第一个 `# 标题` 下方一行，读起来最自然
    if let Some(h1_ix) = lines.iter().position(|l| l.trim_start().starts_with("# ")) {
        let mut out = Vec::with_capacity(lines.len() + 2);
        out.extend_from_slice(&lines[..=h1_ix]);
        out.push("");
        out.push(audio_tag);
        if h1_ix + 1 < lines.len() {
            if !lines[h1_ix + 1].trim().is_empty() {
                out.push("");
            }
            out.extend_from_slice(&lines[h1_ix + 1..]);
        }
        return out.join("\n");
    }
    lines.insert(0, "");
    lines.insert(0, audio_tag);
    lines.join("\n")
}

/// 当用户在逐字稿卡片上把错别字改对时，提取新引入的差异片段用于热词回灌（纯本地）。
pub fn extract_correction_terms(before: &str, after: &str) -> Vec<String> {
    if before.trim() == after.trim() || after.trim().is_empty() {
        return Vec::new();
    }
    let b_chars: Vec<char> = before.chars().collect();
    let a_chars: Vec<char> = after.chars().collect();
    let mut prefix = 0usize;
    while prefix < b_chars.len() && prefix < a_chars.len() && b_chars[prefix] == a_chars[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < b_chars.len().saturating_sub(prefix)
        && suffix < a_chars.len().saturating_sub(prefix)
        && b_chars[b_chars.len() - 1 - suffix] == a_chars[a_chars.len() - 1 - suffix]
    {
        suffix += 1;
    }
    // 向左右各扩 1 个字母/数字，保证英文单词不被截半
    let mut lo = prefix;
    while lo > 0 && a_chars[lo - 1].is_ascii_alphanumeric() {
        lo -= 1;
    }
    let mut hi = a_chars.len().saturating_sub(suffix);
    while hi < a_chars.len() && a_chars[hi].is_ascii_alphanumeric() {
        hi += 1;
    }
    if lo >= hi {
        return Vec::new();
    }
    let changed: String = a_chars[lo..hi].iter().collect();
    let mut terms = Vec::new();
    for piece in changed.split(|c: char| {
        c.is_whitespace() || matches!(c, '，' | '。' | '、' | '；' | '：' | '！' | '？' | ',' | '.' | ';' | ':')
    }) {
        let p = piece.trim();
        if p.chars().count() >= 2 && p.chars().count() <= 24 {
            terms.push(p.to_string());
        }
    }
    if terms.is_empty() {
        let trimmed = changed.trim();
        if trimmed.chars().count() >= 2 && trimmed.chars().count() <= 24 {
            terms.push(trimmed.to_string());
        }
    }
    terms
}

/// 在接近中点的句末标点（或逗号/空格/字符中点）把一条过长发言拆成两段。
pub fn split_utterance_text(text: &str) -> Option<(String, String)> {
    let trimmed = text.trim();
    let char_count = trimmed.chars().count();
    if char_count < 4 {
        return None;
    }
    let mid_byte = trimmed.len() / 2;

    // 1. 优先找最靠近中点的句末标点
    let mut best_punct: Option<(usize, usize)> = None; // (dist, byte_after_punct)
    for (idx, ch) in trimmed.char_indices() {
        let after = idx + ch.len_utf8();
        if after >= trimmed.len() || idx == 0 {
            continue;
        }
        let is_sentence_end = matches!(ch, '。' | '！' | '？' | '!' | '?' | '\n')
            || (ch == '.' && trimmed[after..].starts_with(' '));
        if is_sentence_end {
            let dist = after.abs_diff(mid_byte);
            if best_punct.is_none_or(|(d, _)| dist < d) {
                best_punct = Some((dist, after));
            }
        }
    }
    if let Some((_, cut)) = best_punct {
        let a = trimmed[..cut].trim();
        let b = trimmed[cut..].trim();
        if !a.is_empty() && !b.is_empty() {
            return Some((a.to_string(), b.to_string()));
        }
    }

    // 2. 次选逗号/分号/空格
    let mut best_soft: Option<(usize, usize)> = None;
    for (idx, ch) in trimmed.char_indices() {
        let after = idx + ch.len_utf8();
        if after >= trimmed.len() || idx == 0 {
            continue;
        }
        if matches!(ch, '，' | '；' | ',' | ';' | ' ') {
            let dist = after.abs_diff(mid_byte);
            if best_soft.is_none_or(|(d, _)| dist < d) {
                best_soft = Some((dist, after));
            }
        }
    }
    if let Some((_, cut)) = best_soft {
        let a = trimmed[..cut].trim();
        let b = trimmed[cut..].trim();
        if !a.is_empty() && !b.is_empty() {
            return Some((a.to_string(), b.to_string()));
        }
    }

    // 3. 兜底按字符中点切分
    let half_chars = char_count / 2;
    let cut = trimmed
        .char_indices()
        .nth(half_chars)
        .map(|(i, _)| i)?;
    let a = trimmed[..cut].trim();
    let b = trimmed[cut..].trim();
    (!a.is_empty() && !b.is_empty()).then(|| (a.to_string(), b.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entries() -> Vec<TranscriptEntry> {
        vec![
            TranscriptEntry {
                id: 1,
                track: MeetingTrack::RemoteLoopback,
                speaker: "张工".into(),
                speaker_locked: true,
                start_secs: 902,
                reveal: StreamReveal::settled("我们把 WASAPI 进程回环作为默认方案。".into()),
                text: "我们把 WASAPI 进程回环作为默认方案。".into(),
                starred: true,
                edited: false,
                animate_enter: false,
            },
            TranscriptEntry {
                id: 2,
                track: MeetingTrack::LocalMic,
                speaker: "我".into(),
                speaker_locked: false,
                start_secs: 918,
                reveal: StreamReveal::settled("好的，我来写进 Plume 设计文档。".into()),
                text: "好的，我来写进 Plume 设计文档。".into(),
                starred: false,
                edited: false,
                animate_enter: false,
            },
        ]
    }

    #[test]
    fn meeting_markdown_roundtrip_preserves_notes_audio_and_transcript() {
        let notes = "# 产品周会\n\n## 会议纪要\n- [ ] 确认阶段 2 交付\n";
        let merged = merge_meeting_into_markdown(
            notes,
            "会议逐字稿",
            &sample_entries(),
            Some("C:/Users/demo/Videos/Plume/2026/12/31/meeting.wav"),
            1935,
            "2026-12-31 14:00",
            &["张工".into(), "我".into()],
        );
        assert!(merged.contains("type: meeting"));
        assert!(merged.contains("duration: 32:15"));
        assert!(merged.contains("speakers: [张工, 我]"));
        assert!(merged.contains("<audio src=\"C:/Users/demo/Videos/Plume/2026/12/31/meeting.wav\" controls></audio>"));
        assert!(merged.contains("- [ ] 确认阶段 2 交付"));
        assert!(merged.contains(TRANSCRIPT_START));
        assert!(merged.contains(TRANSCRIPT_END));

        // 幂等二次合并不会重复插 audio 或重复写逐字稿
        let merged2 = merge_meeting_into_markdown(
            &merged,
            "会议逐字稿",
            &sample_entries(),
            Some("C:/Users/demo/Videos/Plume/2026/12/31/meeting.wav"),
            1935,
            "2026-12-31 14:00",
            &["张工".into(), "我".into()],
        );
        assert_eq!(merged2.matches("<audio ").count(), 1);
        assert_eq!(merged2.matches(TRANSCRIPT_START).count(), 1);

        let (parsed, audio) = parse_meeting_document(&merged2, "我");
        assert_eq!(audio.as_deref(), Some("C:/Users/demo/Videos/Plume/2026/12/31/meeting.wav"));
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].speaker, "张工");
        assert_eq!(parsed[0].start_secs, 902);
        assert!(parsed[0].starred);
        assert_eq!(parsed[1].track, MeetingTrack::LocalMic);
        assert_eq!(parsed[1].text, "好的，我来写进 Plume 设计文档。");
    }

    #[test]
    fn extract_correction_terms_captures_fixed_jargon() {
        let terms = extract_correction_terms(
            "今天讨论 Plum 和小模型架构",
            "今天讨论 Plume 和 tinyasr 架构",
        );
        assert!(terms.iter().any(|t| t == "Plume"), "got {terms:?}");
        assert!(terms.iter().any(|t| t == "tinyasr"), "got {terms:?}");
    }

    #[test]
    fn split_utterance_prefers_sentence_boundaries() {
        let (a, b) = split_utterance_text("前半句讨论接口设计。后半句确认验收时间。").unwrap();
        assert_eq!(a, "前半句讨论接口设计。");
        assert_eq!(b, "后半句确认验收时间。");
    }

    #[test]
    fn audio_html_is_recognized_by_extract_video_src() {
        let tag = crate::markdown::richtext::audio_html("C:/rec/meeting.wav");
        assert_eq!(
            crate::markdown::richtext::extract_video_src(&tag).as_deref(),
            Some("C:/rec/meeting.wav")
        );
    }
}
