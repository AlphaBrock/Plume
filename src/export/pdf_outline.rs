//! 纯 Rust PDF 1.4 书签大纲（`/Outlines`）增量注入器：
//! - Chromium / WebView2 `PrintToPdf` 默认不生成 PDF 侧边栏书签，但会为页面内带 `<a href="#anchor">`
//!   引用的锚点写出带精确分页与坐标的 `/Dests` 字典（例如 `/plume-pdf-h0 [2 0 R /XYZ 6 776.25 0]`）；
//! - 本模块按 ISO 32000-1 标准解析原 PDF 的 `xref` / `trailer` / `/Catalog` / `/Dests`，
//!   构建完整的 H1–H6 嵌套 `/Outlines` 书签树（UTF-16BE BOM 标题，完美支持中文/日韩/Emoji），
//!   并以无损 PDF 增量更新（Incremental Update）追加到文件末尾，同时设置 `/PageMode /UseOutlines`，
//!   使 Edge / Chrome / Adobe Acrobat / WPS PDF / Foxit / macOS 预览均可直接打开原生侧边栏目录。

use std::collections::HashMap;
use std::fmt::Write as _;

use super::html::ExportHeading;

#[derive(Clone, Debug)]
struct OutlineNode {
    title: String,
    dest: String,
    parent: Option<usize>,
    children: Vec<usize>,
    descendant_count: usize,
}

/// 向 WebView2 生成的 PDF 字节流注入 H1–H6 嵌套侧边栏书签大纲。
/// 若无标题或无法解析原 PDF 结构（例如未来版本改用压缩 xref 流），返回 `Ok(None)` 保留原 PDF 不做破坏。
pub fn inject_pdf_outlines(
    pdf: &[u8],
    headings: &[ExportHeading],
) -> Result<Option<Vec<u8>>, String> {
    if headings.is_empty() || !pdf.starts_with(b"%PDF-") {
        return Ok(None);
    }

    let prev_xref = match parse_startxref(pdf) {
        Some(off) => off,
        None => return Ok(None),
    };
    let trailer = match parse_trailer(pdf) {
        Some(t) => t,
        None => return Ok(None),
    };
    let offsets = parse_xref_table(pdf, prev_xref);
    if offsets.is_empty() {
        return Ok(None);
    }

    let Some(root_body) = read_obj_body(pdf, &offsets, trailer.root_id) else {
        return Ok(None);
    };
    let Some(catalog_inner) = extract_top_dict_inner(root_body) else {
        return Ok(None);
    };

    // 1. 提取命名目标映射（优先 `/Dests D 0 R` 或内联 `/Dests <<...>>`，兼容 `/Names -> /Dests`）
    let mut dest_map = extract_dest_map(pdf, &offsets, catalog_inner);
    if dest_map.is_empty() {
        // 兜底：至少指向第一页，避免完全无跳转目标
        if let Some(first_page_ref) = find_first_page_ref(pdf, &offsets, catalog_inner) {
            for h in headings {
                dest_map.insert(h.pdf_anchor.clone(), format!("[{first_page_ref} /Fit]"));
            }
        } else {
            return Ok(None);
        }
    }
    let fallback_dest = find_first_page_ref(pdf, &offsets, catalog_inner)
        .map(|r| format!("[{r} /Fit]"));

    // 2. 按 H1–H6 层级构建嵌套书签树
    let mut nodes: Vec<OutlineNode> = Vec::with_capacity(headings.len());
    let mut top_children: Vec<usize> = Vec::new();
    let mut stack: Vec<(u8, usize)> = Vec::new();

    for h in headings {
        let title = h.title.trim();
        if title.is_empty() {
            continue;
        }
        let Some(dest) = dest_map
            .get(&h.pdf_anchor)
            .map(|d| normalize_xyz_dest(d))
            .or_else(|| fallback_dest.clone())
        else {
            continue;
        };
        let depth = h.depth.clamp(1, 6);
        while stack.last().is_some_and(|(d, _)| *d >= depth) {
            stack.pop();
        }
        let parent = stack.last().map(|(_, ix)| *ix);
        let node_idx = nodes.len();
        nodes.push(OutlineNode {
            title: title.to_string(),
            dest,
            parent,
            children: Vec::new(),
            descendant_count: 0,
        });
        match parent {
            Some(p) => nodes[p].children.push(node_idx),
            None => top_children.push(node_idx),
        }
        stack.push((depth, node_idx));
    }

    if nodes.is_empty() || top_children.is_empty() {
        return Ok(None);
    }

    // 自底向上统计每个节点展开后的后代总数（PDF `/Count` 正数表示默认展开）
    for i in (0..nodes.len()).rev() {
        let mut count = nodes[i].children.len();
        for &ch in &nodes[i].children {
            count += nodes[ch].descendant_count;
        }
        nodes[i].descendant_count = count;
    }

    // 3. 构造标准 PDF 增量更新（不改动原字节偏移，零损坏风险）
    let outlines_root_id = trailer.size;
    let first_item_id = outlines_root_id + 1;
    let item_obj_id = |ix: usize| first_item_id + ix as u32;
    let new_size = first_item_id + nodes.len() as u32;

    let mut out = Vec::with_capacity(pdf.len() + nodes.len() * 180 + 512);
    out.extend_from_slice(pdf);
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }

    // 3.1 更新后的 `/Catalog`（保留全部原字段，注入 `/Outlines` 与 `/PageMode /UseOutlines`）
    let cleaned_catalog = strip_catalog_keys(catalog_inner, &["/Outlines", "/PageMode"]);
    let new_root_offset = out.len();
    let catalog_obj = format!(
        "{} 0 obj\n<<{}\n/Outlines {} 0 R\n/PageMode /UseOutlines>>\nendobj\n",
        trailer.root_id,
        cleaned_catalog.trim(),
        outlines_root_id
    );
    out.extend_from_slice(catalog_obj.as_bytes());

    // 3.2 `/Outlines` 根对象
    let mut new_offsets: Vec<usize> = Vec::with_capacity(1 + nodes.len());
    new_offsets.push(out.len());
    let first_top = item_obj_id(*top_children.first().unwrap());
    let last_top = item_obj_id(*top_children.last().unwrap());
    let outlines_root_obj = format!(
        "{outlines_root_id} 0 obj\n<</Type /Outlines\n/First {first_top} 0 R\n/Last {last_top} 0 R\n/Count {}>>\nendobj\n",
        nodes.len()
    );
    out.extend_from_slice(outlines_root_obj.as_bytes());

    // 3.3 各个书签项对象
    for (i, node) in nodes.iter().enumerate() {
        new_offsets.push(out.len());
        let obj_id = item_obj_id(i);
        let parent_id = node.parent.map_or(outlines_root_id, item_obj_id);
        let siblings = match node.parent {
            Some(p) => &nodes[p].children,
            None => &top_children,
        };
        let sib_pos = siblings.iter().position(|&x| x == i).unwrap_or(0);
        let prev_id = sib_pos.checked_sub(1).map(|p| item_obj_id(siblings[p]));
        let next_id = siblings.get(sib_pos + 1).map(|&n| item_obj_id(n));

        let mut obj = String::with_capacity(192);
        let _ = write!(
            obj,
            "{obj_id} 0 obj\n<</Title {}\n/Parent {parent_id} 0 R",
            encode_pdf_utf16be_hex(&node.title)
        );
        if let Some(prev) = prev_id {
            let _ = write!(obj, "\n/Prev {prev} 0 R");
        }
        if let Some(next) = next_id {
            let _ = write!(obj, "\n/Next {next} 0 R");
        }
        if let (Some(&first_ch), Some(&last_ch)) = (node.children.first(), node.children.last()) {
            let _ = write!(
                obj,
                "\n/First {} 0 R\n/Last {} 0 R\n/Count {}",
                item_obj_id(first_ch),
                item_obj_id(last_ch),
                node.descendant_count
            );
        }
        let _ = write!(obj, "\n/Dest {}>>\nendobj\n", node.dest);
        out.extend_from_slice(obj.as_bytes());
    }

    // 3.4 增量 `xref` 表（每条严格 20 字节：`%010d 00000 n \n`）
    let new_xref_offset = out.len();
    let mut xref_buf = String::with_capacity(256 + new_offsets.len() * 24);
    let _ = writeln!(xref_buf, "xref");
    let _ = writeln!(xref_buf, "{} 1", trailer.root_id);
    let _ = writeln!(xref_buf, "{new_root_offset:010} 00000 n ");
    let _ = writeln!(xref_buf, "{outlines_root_id} {}", new_offsets.len());
    for off in new_offsets {
        let _ = writeln!(xref_buf, "{off:010} 00000 n ");
    }
    let _ = writeln!(xref_buf, "trailer");
    let _ = write!(
        xref_buf,
        "<</Size {new_size}\n/Root {} 0 R",
        trailer.root_id
    );
    if let Some(info) = trailer.info_id {
        let _ = write!(xref_buf, "\n/Info {info} 0 R");
    }
    if let Some(id_arr) = &trailer.id_array {
        let _ = write!(xref_buf, "\n/ID {id_arr}");
    }
    let _ = write!(
        xref_buf,
        "\n/Prev {prev_xref}>>\nstartxref\n{new_xref_offset}\n%%EOF\n"
    );
    out.extend_from_slice(xref_buf.as_bytes());
    Ok(Some(out))
}

struct PdfTrailer {
    size: u32,
    root_id: u32,
    info_id: Option<u32>,
    id_array: Option<String>,
}

fn find_last_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .rposition(|w| w == needle)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|w| w == needle)
}

fn parse_startxref(pdf: &[u8]) -> Option<usize> {
    let tail_start = pdf.len().saturating_sub(2048);
    let tail = &pdf[tail_start..];
    let pos = find_last_subslice(tail, b"startxref")?;
    let after = std::str::from_utf8(&tail[pos + 9..]).ok()?;
    after
        .split_whitespace()
        .next()?
        .parse::<usize>()
        .ok()
        .filter(|&off| off < pdf.len())
}

fn parse_trailer(pdf: &[u8]) -> Option<PdfTrailer> {
    let tail_start = pdf.len().saturating_sub(4096);
    let tail = &pdf[tail_start..];
    let pos = find_last_subslice(tail, b"trailer")?;
    let after = &tail[pos + 7..];
    let inner = extract_top_dict_inner(after)?;
    let s = std::str::from_utf8(inner).ok()?;
    let size = parse_dict_u32(s, "/Size")?;
    let root_id = parse_dict_ref(s, "/Root")?;
    let info_id = parse_dict_ref(s, "/Info");
    let id_array = extract_dict_bracket_array(s, "/ID");
    Some(PdfTrailer {
        size,
        root_id,
        info_id,
        id_array,
    })
}

fn parse_xref_table(pdf: &[u8], start: usize) -> HashMap<u32, usize> {
    let mut map = HashMap::new();
    let Some(slice) = pdf.get(start..) else {
        return map;
    };
    let end = find_subslice(slice, b"trailer").unwrap_or(slice.len().min(512 * 1024));
    let Ok(text) = std::str::from_utf8(&slice[..end]) else {
        return map;
    };
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return map;
    };
    if first.trim() != "xref" {
        return map;
    }
    while let Some(header) = lines.next() {
        let parts: Vec<&str> = header.split_whitespace().collect();
        if parts.len() != 2 {
            continue;
        }
        let (Ok(mut obj_id), Ok(count)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>()) else {
            break;
        };
        for _ in 0..count {
            let Some(entry) = lines.next() else {
                break;
            };
            let ep: Vec<&str> = entry.split_whitespace().collect();
            if ep.len() >= 3 && ep[2] == "n" {
                if let Ok(off) = ep[0].parse::<usize>() {
                    map.insert(obj_id, off);
                }
            }
            obj_id += 1;
        }
    }
    map
}

fn read_obj_body<'a>(
    pdf: &'a [u8],
    offsets: &HashMap<u32, usize>,
    obj_id: u32,
) -> Option<&'a [u8]> {
    let &off = offsets.get(&obj_id)?;
    let slice = pdf.get(off..)?;
    let end = find_subslice(slice, b"endobj")?;
    Some(&slice[..end])
}

/// 提取对象中最外层 `<< ... >>` 字典内部字节（支持嵌套 `<<...>>`）。
fn extract_top_dict_inner(bytes: &[u8]) -> Option<&[u8]> {
    let start = find_subslice(bytes, b"<<")?;
    let mut i = start + 2;
    let mut depth = 1usize;
    let mut in_paren = 0usize;
    while i + 1 < bytes.len() {
        let b = bytes[i];
        if in_paren > 0 {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'(' {
                in_paren += 1;
            } else if b == b')' {
                in_paren -= 1;
            }
            i += 1;
            continue;
        }
        if b == b'(' {
            in_paren = 1;
            i += 1;
            continue;
        }
        if b == b'<' && bytes[i + 1] == b'<' {
            depth += 1;
            i += 2;
            continue;
        }
        if b == b'>' && bytes[i + 1] == b'>' {
            depth -= 1;
            if depth == 0 {
                return Some(&bytes[start + 2..i]);
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    None
}

fn extract_dest_map(
    pdf: &[u8],
    offsets: &HashMap<u32, usize>,
    catalog_inner: &[u8],
) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(cat_str) = std::str::from_utf8(catalog_inner) else {
        return map;
    };
    // 1. 直接 `/Dests 21 0 R`（Chromium / Edge SkPDF 默认格式）
    if let Some(dests_id) = parse_dict_ref(cat_str, "/Dests") {
        if let Some(body) = read_obj_body(pdf, offsets, dests_id)
            && let Some(inner) = extract_top_dict_inner(body)
        {
            parse_dests_dict(inner, &mut map);
        }
    } else if let Some(at) = find_key_pos(cat_str, "/Dests") {
        // 内联 `/Dests << ... >>`
        let rest = &catalog_inner[at + 6..];
        if let Some(inner) = extract_top_dict_inner(rest) {
            parse_dests_dict(inner, &mut map);
        }
    }

    // 2. 兼容 `/Names N 0 R` -> `/Dests M 0 R` 名称树
    if map.is_empty()
        && let Some(names_id) = parse_dict_ref(cat_str, "/Names")
        && let Some(names_body) = read_obj_body(pdf, offsets, names_id)
        && let Some(names_inner) = extract_top_dict_inner(names_body)
        && let Ok(names_str) = std::str::from_utf8(names_inner)
        && let Some(dest_tree_id) = parse_dict_ref(names_str, "/Dests")
    {
        collect_name_tree_dests(pdf, offsets, dest_tree_id, &mut map, 0);
    }

    map
}

fn parse_dests_dict(inner: &[u8], map: &mut HashMap<String, String>) {
    let Ok(s) = std::str::from_utf8(inner) else {
        return;
    };
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'/' {
            let name_start = i + 1;
            let mut j = name_start;
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b'[' | b'<' | b'/' | b'(' | b']' | b'>')
            {
                j += 1;
            }
            let name = &s[name_start..j];
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'[' {
                if let Some(rel_end) = s[j..].find(']') {
                    let arr = s[j..=j + rel_end].trim().to_string();
                    map.insert(name.to_string(), arr);
                    i = j + rel_end + 1;
                    continue;
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
}

fn collect_name_tree_dests(
    pdf: &[u8],
    offsets: &HashMap<u32, usize>,
    node_id: u32,
    map: &mut HashMap<String, String>,
    depth: usize,
) {
    if depth > 12 {
        return;
    }
    let Some(body) = read_obj_body(pdf, offsets, node_id) else {
        return;
    };
    let Some(inner) = extract_top_dict_inner(body) else {
        return;
    };
    let Ok(s) = std::str::from_utf8(inner) else {
        return;
    };
    if let Some(kids_str) = extract_dict_bracket_array(s, "/Kids") {
        let tokens: Vec<&str> = kids_str
            .trim_matches(['[', ']'])
            .split_whitespace()
            .collect();
        let mut k = 0;
        while k + 2 < tokens.len() {
            if tokens[k + 1] == "0" && tokens[k + 2] == "R" {
                if let Ok(kid_id) = tokens[k].parse::<u32>() {
                    collect_name_tree_dests(pdf, offsets, kid_id, map, depth + 1);
                }
                k += 3;
            } else {
                k += 1;
            }
        }
    }
    if let Some(names_arr) = extract_dict_bracket_array(s, "/Names") {
        // 只剥除外层单个 `[` 与 `]`，避免 `trim_matches` 把末尾目标数组 `[page /XYZ ...]` 的右括号 `]` 一并删掉
        let trimmed = names_arr.trim();
        let content = trimmed
            .strip_prefix('[')
            .and_then(|inner| inner.strip_suffix(']'))
            .unwrap_or(trimmed);
        let bytes = content.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'(' {
                let start = i + 1;
                if let Some(rel_end) = content[start..].find(')') {
                    let key = &content[start..start + rel_end];
                    let mut j = start + rel_end + 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b'[' {
                        if let Some(ae) = content[j..].find(']') {
                            map.insert(key.to_string(), content[j..=j + ae].to_string());
                            i = j + ae + 1;
                            continue;
                        }
                    }
                }
            }
            i += 1;
        }
    }
}

fn find_first_page_ref(
    pdf: &[u8],
    offsets: &HashMap<u32, usize>,
    catalog_inner: &[u8],
) -> Option<String> {
    let cat_str = std::str::from_utf8(catalog_inner).ok()?;
    let mut pages_id = parse_dict_ref(cat_str, "/Pages")?;
    for _ in 0..8 {
        let body = read_obj_body(pdf, offsets, pages_id)?;
        let inner = extract_top_dict_inner(body)?;
        let s = std::str::from_utf8(inner).ok()?;
        let kids = extract_dict_bracket_array(s, "/Kids")?;
        let tokens: Vec<&str> = kids.trim_matches(['[', ']']).split_whitespace().collect();
        if tokens.len() < 3 || tokens[1] != "0" || tokens[2] != "R" {
            return None;
        }
        let child_id: u32 = tokens[0].parse().ok()?;
        let child_body = read_obj_body(pdf, offsets, child_id)?;
        let child_str = std::str::from_utf8(child_body).ok()?;
        if child_str.contains("/Type /Pages") {
            pages_id = child_id;
            continue;
        }
        return Some(format!("{child_id} 0 R"));
    }
    None
}

fn find_key_pos(s: &str, key: &str) -> Option<usize> {
    let mut search = 0;
    while let Some(rel) = s[search..].find(key) {
        let pos = search + rel;
        let end = pos + key.len();
        let next = s.as_bytes().get(end).copied();
        if next.is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'<' | b'[' | b'/' | b'(')) {
            return Some(pos);
        }
        search = end;
    }
    None
}

fn parse_dict_u32(s: &str, key: &str) -> Option<u32> {
    let pos = find_key_pos(s, key)?;
    s[pos + key.len()..].split_whitespace().next()?.parse().ok()
}

fn parse_dict_ref(s: &str, key: &str) -> Option<u32> {
    let pos = find_key_pos(s, key)?;
    let mut it = s[pos + key.len()..].split_whitespace();
    let num: u32 = it.next()?.parse().ok()?;
    let gen_num = it.next()?;
    let r = it.next()?;
    (gen_num == "0" && r == "R").then_some(num)
}

fn extract_dict_bracket_array(s: &str, key: &str) -> Option<String> {
    let pos = find_key_pos(s, key)?;
    let rest = s[pos + key.len()..].trim_start();
    if !rest.starts_with('[') {
        return None;
    }
    let mut depth = 0usize;
    for (ix, ch) in rest.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(rest[..=ix].to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// 从原 `/Catalog` 字典内部剔除指定的顶层键（如旧的 `/Outlines 12 0 R` 或 `/PageMode /UseNone`）。
fn strip_catalog_keys(catalog_inner: &[u8], keys: &[&str]) -> String {
    let raw = String::from_utf8_lossy(catalog_inner).into_owned();
    let mut out = raw;
    for key in keys {
        while let Some(pos) = find_key_pos(&out, key) {
            let after = pos + key.len();
            let rest = &out[after..];
            // 扫描到下一个 `/` 键起点或末尾
            let skip = match rest.trim_start().as_bytes().first() {
                Some(b'/') => {
                    // 形如 `/PageMode /UseOutlines`
                    let ws_lead = rest.len() - rest.trim_start().len();
                    let val_rest = &rest[ws_lead + 1..];
                    let val_len = val_rest
                        .find(|c: char| c.is_ascii_whitespace() || matches!(c, '/' | '<' | '>' | '['))
                        .unwrap_or(val_rest.len());
                    ws_lead + 1 + val_len
                }
                _ => {
                    // 形如 `/Outlines 12 0 R`
                    let mut tokens = 0usize;
                    let mut end = 0usize;
                    let mut in_tok = false;
                    for (ix, ch) in rest.char_indices() {
                        if ch.is_ascii_whitespace() {
                            if in_tok {
                                in_tok = false;
                                if tokens >= 3 {
                                    end = ix;
                                    break;
                                }
                            }
                        } else if !in_tok {
                            in_tok = true;
                            tokens += 1;
                        }
                        end = ix + ch.len_utf8();
                    }
                    end
                }
            };
            out.replace_range(pos..after + skip, "");
        }
    }
    out
}

/// 将 Chromium 写出的 `[page 0 R /XYZ <left> <top> 0]` 规范化为 `[page 0 R /XYZ null <top> null]`：
/// 保留精确的垂直定位 `<top>`，同时避免居中标题的 `<left>` 导致放大阅读时横向偏移，
/// 并按 ISO 32000-1 标准用 `null` 明确保持阅读器当前缩放比例不变。
fn normalize_xyz_dest(dest: &str) -> String {
    let trimmed = dest.trim();
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let tokens: Vec<&str> = inner.split_whitespace().collect();
        if tokens.len() == 7 && tokens[1] == "0" && tokens[2] == "R" && tokens[3] == "/XYZ" {
            let page = tokens[0];
            let top = tokens[5];
            return format!("[{page} 0 R /XYZ null {top} null]");
        }
    }
    trimmed.to_string()
}

/// 将任意 UTF-8 书签标题编码为标准 PDF UTF-16BE Hex 字符串（`<FEFF...>`），完美支持中文与 Emoji。
fn encode_pdf_utf16be_hex(s: &str) -> String {
    let mut out = String::with_capacity(6 + s.len() * 4);
    out.push_str("<FEFF");
    for unit in s.encode_utf16() {
        let _ = write!(out, "{unit:04X}");
    }
    out.push('>');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_minimal_chromium_like_pdf() -> Vec<u8> {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets = vec![0usize];

        offsets.push(pdf.len());
        pdf.extend_from_slice(b"1 0 obj\n<</Type /Catalog\n/Pages 2 0 R\n/Dests 5 0 R>>\nendobj\n");

        offsets.push(pdf.len());
        pdf.extend_from_slice(b"2 0 obj\n<</Type /Pages\n/Count 2\n/Kids [3 0 R 4 0 R]>>\nendobj\n");

        offsets.push(pdf.len());
        pdf.extend_from_slice(b"3 0 obj\n<</Type /Page\n/Parent 2 0 R\n/MediaBox [0 0 595 842]>>\nendobj\n");

        offsets.push(pdf.len());
        pdf.extend_from_slice(b"4 0 obj\n<</Type /Page\n/Parent 2 0 R\n/MediaBox [0 0 595 842]>>\nendobj\n");

        offsets.push(pdf.len());
        pdf.extend_from_slice(
            b"5 0 obj\n<</plume-pdf-h0 [3 0 R /XYZ 6 776.25 0]\n/plume-pdf-h1 [3 0 R /XYZ 6 620 0]\n/plume-pdf-h2 [4 0 R /XYZ 6 750 0]>>\nendobj\n",
        );

        let xref_off = pdf.len();
        let mut tail = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len());
        for &off in &offsets[1..] {
            let _ = writeln!(tail, "{off:010} 00000 n ");
        }
        let _ = write!(
            tail,
            "trailer\n<</Size {}\n/Root 1 0 R>>\nstartxref\n{xref_off}\n%%EOF\n",
            offsets.len()
        );
        pdf.extend_from_slice(tail.as_bytes());
        pdf
    }

    #[test]
    fn injects_nested_h1_h6_outlines_with_exact_dests_and_valid_xref() {
        let base_pdf = build_minimal_chromium_like_pdf();
        let headings = vec![
            ExportHeading {
                depth: 1,
                title: "Quiet 指南".into(),
                slug: "quiet-指南".into(),
                pdf_anchor: "plume-pdf-h0".into(),
            },
            ExportHeading {
                depth: 2,
                title: "功能介绍".into(),
                slug: "功能介绍".into(),
                pdf_anchor: "plume-pdf-h1".into(),
            },
            ExportHeading {
                depth: 3,
                title: "性能测试".into(),
                slug: "性能测试".into(),
                pdf_anchor: "plume-pdf-h2".into(),
            },
        ];

        let updated = inject_pdf_outlines(&base_pdf, &headings)
            .expect("inject ok")
            .expect("pdf modified");
        assert!(updated.starts_with(&base_pdf), "original bytes preserved untouched");
        let text = String::from_utf8_lossy(&updated);
        assert!(text.contains("/Outlines 6 0 R"));
        assert!(text.contains("/PageMode /UseOutlines"));
        assert!(text.contains("/Type /Outlines"));
        assert!(text.contains("/Dest [3 0 R /XYZ null 776.25 null]"));
        assert!(text.contains("/Dest [3 0 R /XYZ null 620 null]"));
        assert!(text.contains("/Dest [4 0 R /XYZ null 750 null]"));
        // 验证嵌套层级：h0(7) -> First 8, Last 8, Count 2; h1(8) -> Parent 7, First 9, Last 9, Count 1; h2(9) -> Parent 8
        assert!(text.contains("/First 8 0 R\n/Last 8 0 R\n/Count 2"));
        assert!(text.contains("/Parent 7 0 R"));
        assert!(text.contains("/Parent 8 0 R"));
        // 验证增量 xref 偏移指向准确对象头
        let new_xref = parse_startxref(&updated).expect("new startxref");
        assert!(updated[new_xref..].starts_with(b"xref\n"));
        let new_offsets = parse_xref_table(&updated, new_xref);
        assert!(updated[new_offsets[&1]..].starts_with(b"1 0 obj\n"));
        assert!(updated[new_offsets[&6]..].starts_with(b"6 0 obj\n"));
        assert!(updated[new_offsets[&7]..].starts_with(b"7 0 obj\n"));
        assert!(updated[new_offsets[&8]..].starts_with(b"8 0 obj\n"));
        assert!(updated[new_offsets[&9]..].starts_with(b"9 0 obj\n"));
    }

    #[test]
    fn name_tree_leaf_preserves_last_destination_bracket() {
        let mut pdf = Vec::new();
        let mut offsets = vec![0usize];
        let mut add = |id: u32, body: &str| {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
        };
        add(1, "<</Names [(plume-pdf-h0) [3 0 R /XYZ null 700 null] (plume-pdf-h1) [4 0 R /XYZ null 500 null]]>>");
        let map_offsets: HashMap<u32, usize> = [(1u32, offsets[1])].into_iter().collect();
        let mut dests = HashMap::new();
        collect_name_tree_dests(&pdf, &map_offsets, 1, &mut dests, 0);
        assert_eq!(dests.get("plume-pdf-h0").map(String::as_str), Some("[3 0 R /XYZ null 700 null]"));
        assert_eq!(dests.get("plume-pdf-h1").map(String::as_str), Some("[4 0 R /XYZ null 500 null]"));
    }
}
