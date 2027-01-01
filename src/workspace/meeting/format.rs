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

/// 回读会议文档得到的内容。
pub struct ParsedMeeting {
    pub entries: Vec<TranscriptEntry>,
    pub audio_src: Option<String>,
    /// 本机说话人改过名时的默认名字（来自 frontmatter `local_speakers` 的第一项）
    pub local_label: Option<String>,
}

/// 从已有会议 Markdown 文档回读逐字稿条目与可选 `<audio>` 路径（便于再次打开旧会议继续整理或续录）。
pub fn parse_meeting_document(md: &str, local_default_speaker: &str) -> ParsedMeeting {
    let normalized = md.replace("\r\n", "\n");
    let local_speakers = split_frontmatter(&normalized)
        .1
        .map(|yaml| read_local_speakers(&yaml))
        .unwrap_or_default();
    let raw = transcript_bounds(md)
        .map(|b| scan_transcript_body(&md[b.body]).0)
        .unwrap_or_default();
    let entries = (1u64..)
        .zip(raw)
        .map(|(id, e)| {
            let is_local = if local_speakers.is_empty() {
                e.speaker == local_default_speaker || e.speaker == "我" || e.speaker == "Me"
            } else {
                local_speakers.contains(&clean_speaker(&e.speaker))
            };
            TranscriptEntry {
                id,
                track: if is_local { MeetingTrack::LocalMic } else { MeetingTrack::RemoteLoopback },
                speaker: e.speaker,
                speaker_locked: true,
                start_secs: e.start_secs,
                reveal: StreamReveal::settled(e.text.clone()),
                text: e.text,
                starred: e.starred,
                edited: false,
                animate_enter: false,
            }
        })
        .collect();
    ParsedMeeting {
        entries,
        audio_src: extract_audio_src_from_doc(md),
        local_label: local_speakers.into_iter().next(),
    }
}

struct TranscriptBounds {
    start: usize,
    body: std::ops::Range<usize>,
    end: usize,
}

/// 逐字稿分区的位置；缺少结束标记时一直算到文末，由 `scan_transcript_body` 分出不属于逐字稿的内容。
fn transcript_bounds(md: &str) -> Option<TranscriptBounds> {
    let start = md.find(TRANSCRIPT_START)?;
    let body_start = start + TRANSCRIPT_START.len();
    Some(match md[body_start..].find(TRANSCRIPT_END) {
        Some(rel) => TranscriptBounds {
            start,
            body: body_start..body_start + rel,
            end: body_start + rel + TRANSCRIPT_END.len(),
        },
        None => TranscriptBounds { start, body: body_start..md.len(), end: md.len() },
    })
}

struct RawEntry {
    speaker: String,
    start_secs: u64,
    text: String,
    starred: bool,
}

/// 解析一条发言的首行：`**[MM:SS] 说话人**：正文`（已去掉引用符号，兼容中英文冒号）。
fn parse_entry_head(mut line: &str) -> Option<RawEntry> {
    let starred = if let Some(after_star) = line.strip_prefix("⭐") {
        line = after_star.trim();
        true
    } else {
        false
    };
    let after_bold = line.strip_prefix("**[")?;
    let (ts, after_ts) = after_bold.split_once(']')?;
    let start_secs = parse_timestamp(ts)?;
    let (speaker, text) = after_ts.split_once("**")?;
    let text = text.trim_start();
    let text = text.strip_prefix(['：', ':']).unwrap_or(text).trim_start();
    Some(RawEntry {
        speaker: speaker.trim().to_string(),
        start_secs,
        text: text.to_string(),
        starred,
    })
}

/// 把续行接到发言末尾（去掉硬换行留下的反斜杠，两侧都是英文时补空格）。
fn append_continuation(text: &mut String, line: &str) {
    let kept = text.trim_end().trim_end_matches('\\').len();
    text.truncate(kept);
    if text.ends_with(|c: char| c.is_ascii() && !c.is_whitespace())
        && line.starts_with(|c: char| c.is_ascii())
    {
        text.push(' ');
    }
    text.push_str(line);
}

/// 扫描逐字稿分区，返回发言与不属于发言的其他内容。回读和剥离共用这一份规则，
/// 保证从文档里剥掉的每一行要么进了发言，要么留在正文。
fn scan_transcript_body(body: &str) -> (Vec<RawEntry>, String) {
    let mut entries: Vec<RawEntry> = Vec::new();
    let mut others: Vec<&str> = Vec::new();
    let mut heading_seen = false;
    // 上一段内容是否属于发言；`adjacent` 表示中间没有空行
    let (mut in_entry, mut adjacent) = (false, false);
    for raw in body.lines() {
        let line = raw.trim();
        if line.is_empty() {
            adjacent = false;
            if !in_entry {
                others.push("");
            }
            continue;
        }
        if let Some(quoted) = line.strip_prefix('>').map(str::trim) {
            if let Some(entry) = parse_entry_head(quoted) {
                entries.push(entry);
                (in_entry, adjacent) = (true, true);
                continue;
            }
            if in_entry && let Some(last) = entries.last_mut() {
                if !quoted.is_empty() {
                    append_continuation(&mut last.text, quoted);
                }
                adjacent = true;
                continue;
            }
        } else if !heading_seen && entries.is_empty() && line.starts_with("## ") {
            // 落盘时自动写入的分区标题，每次重新生成
            heading_seen = true;
            continue;
        } else if in_entry
            && adjacent
            && !line.starts_with(['#', '-', '*', '+', '`', '~', '<', '|', '$'])
            && !line.starts_with(|c: char| c.is_ascii_digit())
            && let Some(last) = entries.last_mut()
        {
            // 引用块后紧跟的普通文字在 Markdown 里仍属于该引用
            append_continuation(&mut last.text, line);
            continue;
        }
        if in_entry && others.last().is_some_and(|l| !l.is_empty()) {
            others.push("");
        }
        (in_entry, adjacent) = (false, false);
        others.push(raw.trim_end());
    }
    (entries, others.join("\n").trim_matches('\n').to_string())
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

/// 剥离文档中原有的 `<!-- plume:transcript:start --> ... <!-- plume:transcript:end -->` 区间，保留手写纪要正文；
/// 分区里不属于发言的内容（用户补写的备注等）留在原位置。
pub fn strip_transcript_section(md: &str) -> String {
    let Some(bounds) = transcript_bounds(md) else {
        return md.to_string();
    };
    let (_, others) = scan_transcript_body(&md[bounds.body]);
    let before = md[..bounds.start].trim_end();
    let tail = md[bounds.end..].trim_start_matches(['\r', '\n']);
    let mut out = String::new();
    for part in [before, others.as_str(), tail] {
        if part.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(part);
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// 将右侧逐字稿、会议元信息与可选录音卡片幂等地合并回整篇 Markdown 文档，不破坏左侧手写纪要。
/// `local_speakers` 是本机说话人用过的名字（默认名在前），改过名时才非空，回读时靠它区分音轨。
#[allow(clippy::too_many_arguments)]
pub fn merge_meeting_into_markdown(
    current_md: &str,
    transcript_heading: &str,
    entries: &[TranscriptEntry],
    audio_src: Option<&str>,
    duration_secs: u64,
    date_str: &str,
    speakers: &[String],
    local_speakers: &[String],
) -> String {
    let normalized = current_md.replace("\r\n", "\n");
    let (mut doc_without_transcript, existing_yaml) = split_frontmatter(&normalized);
    doc_without_transcript = strip_transcript_section(&doc_without_transcript);

    // 1. 更新或构建轻量 YAML frontmatter（保留用户自己写的额外字段）
    let yaml = upsert_meeting_frontmatter(
        existing_yaml.as_deref(),
        date_str,
        duration_secs,
        speakers,
        local_speakers,
    );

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

/// 写进 frontmatter 列表的说话人名字：去掉会破坏列表的字符。
fn clean_speaker(name: &str) -> String {
    name.replace([',', '[', ']'], " ").trim().to_string()
}

fn speaker_list(names: &[String]) -> String {
    names
        .iter()
        .map(|s| clean_speaker(s))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

fn read_local_speakers(yaml: &str) -> Vec<String> {
    yaml.lines()
        .find_map(|l| l.strip_prefix("local_speakers:"))
        .map(|v| {
            v.trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .split(',')
                .map(|s| s.trim().trim_matches(['"', '\'']).to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// 删除顶层键 `key` 及其下属的缩进行、列表项，返回原来的行号。
fn remove_yaml_key(lines: &mut Vec<String>, key: &str) -> Option<usize> {
    let prefix = format!("{key}:");
    let at = lines.iter().position(|l| l.starts_with(&prefix))?;
    let nested = lines[at + 1..]
        .iter()
        .take_while(|l| l.starts_with([' ', '\t', ']']) || *l == "-" || l.starts_with("- "))
        .count();
    lines.drain(at..=at + nested);
    Some(at)
}

fn set_yaml_key(lines: &mut Vec<String>, key: &str, val: &str) {
    let at = remove_yaml_key(lines, key).unwrap_or(lines.len());
    lines.insert(at, format!("{key}: {val}"));
}

fn upsert_meeting_frontmatter(
    existing: Option<&str>,
    date_str: &str,
    duration_secs: u64,
    speakers: &[String],
    local_speakers: &[String],
) -> String {
    let dur = format_timestamp(duration_secs);
    let spk_list = speaker_list(speakers);
    let local_list = speaker_list(local_speakers);

    let mut lines: Vec<String> = existing
        .map(|y| y.lines().map(str::to_string).collect())
        .unwrap_or_default();

    set_yaml_key(&mut lines, "type", "meeting");
    if !date_str.is_empty() && !lines.iter().any(|l| l.starts_with("date:")) {
        lines.push(format!("date: {date_str}"));
    }
    if duration_secs > 0 {
        set_yaml_key(&mut lines, "duration", &dur);
    }
    if !spk_list.is_empty() {
        set_yaml_key(&mut lines, "speakers", &format!("[{spk_list}]"));
    }
    if local_list.is_empty() {
        remove_yaml_key(&mut lines, "local_speakers");
    } else {
        set_yaml_key(&mut lines, "local_speakers", &format!("[{local_list}]"));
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
            &[],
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
            &[],
        );
        assert_eq!(merged2.matches("<audio ").count(), 1);
        assert_eq!(merged2.matches(TRANSCRIPT_START).count(), 1);

        let ParsedMeeting { entries: parsed, audio_src, .. } = parse_meeting_document(&merged2, "我");
        assert_eq!(audio_src.as_deref(), Some("C:/Users/demo/Videos/Plume/2026/12/31/meeting.wav"));
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].speaker, "张工");
        assert_eq!(parsed[0].start_secs, 902);
        assert!(parsed[0].starred);
        assert_eq!(parsed[1].track, MeetingTrack::LocalMic);
        assert_eq!(parsed[1].text, "好的，我来写进 Plume 设计文档。");
    }

    /// 用户在逐字稿区里补写、拆行的内容，不论进入哪一边都不能丢。
    #[test]
    fn user_edits_inside_transcript_section_survive() {
        let md = format!(
            "# 周会\n\n{TRANSCRIPT_START}\n## 会议逐字稿\n\n> **[00:10] 张工**：前半句，\\\n> 后半句。\n\n这里要追问预算\n\n> **[00:20] 我**：好的\n接着补一句\n{TRANSCRIPT_END}\n\n## 附录\n"
        );
        let parsed = parse_meeting_document(&md, "我").entries;
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].text, "前半句，后半句。");
        assert_eq!(parsed[1].text, "好的接着补一句");
        assert_eq!(strip_transcript_section(&md), "# 周会\n\n这里要追问预算\n\n## 附录\n");

        // 结束标记被删掉时，后面的正文要留下
        let open = md.replace(TRANSCRIPT_END, "");
        assert_eq!(parse_meeting_document(&open, "我").entries.len(), 2);
        assert_eq!(strip_transcript_section(&open), "# 周会\n\n这里要追问预算\n\n## 附录\n");
    }

    #[test]
    fn frontmatter_update_replaces_block_lists_and_keeps_nested_keys() {
        let md = "---\nspeakers:\n  - 张工\n  - 李工\nproject:\n  type: internal\n  date: x\ntitle: 周会\n---\n\n正文\n";
        let out = merge_meeting_into_markdown(
            md, "会议逐字稿", &[], None, 60, "2026-12-31 14:00", &["张工".into()], &[],
        );
        assert_eq!(
            split_frontmatter(&out).1.unwrap(),
            "speakers: [张工]\nproject:\n  type: internal\n  date: x\ntitle: 周会\ntype: meeting\ndate: 2026-12-31 14:00\nduration: 01:00"
        );
    }

    #[test]
    fn renamed_local_speaker_keeps_its_track() {
        let mut entries = sample_entries();
        entries[1].speaker = "小李".into();
        let out = merge_meeting_into_markdown(
            "# 周会\n", "会议逐字稿", &entries, None, 0, "", &["张工".into(), "小李".into()], &["小李".into()],
        );
        let parsed = parse_meeting_document(&out, "我");
        assert_eq!(parsed.local_label.as_deref(), Some("小李"));
        assert_eq!(parsed.entries[0].track, MeetingTrack::RemoteLoopback);
        assert_eq!(parsed.entries[1].track, MeetingTrack::LocalMic);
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
        // 单行标签会被解析成段落，也要显示成播放卡片
        let doc = crate::markdown::richtext::RichDoc::from_markdown(&format!("# 会议\n\n{tag}\n"), None);
        assert_eq!(doc.blocks[1].video_src().as_deref(), Some("C:/rec/meeting.wav"));
    }
}
