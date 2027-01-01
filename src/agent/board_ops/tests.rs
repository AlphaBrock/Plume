use std::fs;
use std::path::PathBuf;

use super::*;
use crate::agent::headless::{Ctx, HeadlessEnv, call};
use crate::agent::paths;
use crate::markdown::richtext::RichDoc;
use crate::whiteboard::codec::file;
use crate::whiteboard::render;

const FLOW: &str = "flowchart TD\n A[数据集]:::input --> B[模型]:::emphasis\n B --> C[评估]:::output";

struct Ws {
    base: PathBuf,
    env: HeadlessEnv,
}

impl Ws {
    fn new(tag: &str, text: &str) -> Self {
        let base = std::env::temp_dir().join(format!("plume-board-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("a.md"), text).unwrap();
        let env = HeadlessEnv::open(paths::canonical_roots([&base]), false);
        Self { base, env }
    }

    fn call(&self, tool: &str, args: Value) -> Result<Value, ToolError> {
        call(tool, &args, &Ctx::headless(&self.env, None, None))
    }

    fn text(&self) -> String {
        fs::read_to_string(self.base.join("a.md")).unwrap()
    }

    /// 唯一那块白板
    fn board(&self) -> Board {
        let doc = RichDoc::from_markdown(&self.text(), None);
        Board::read(doc.blocks.iter().find_map(whiteboard_code).unwrap()).unwrap()
    }
}

impl Drop for Ws {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
fn drawing_reading_and_redrawing_a_figure() {
    let ws = Ws::new("loop", "# 方法\r\n\r\n正文。\r\n\r\n# 结果\r\n");
    let out = ws.call("draw_board", json!({"path": "a.md", "mermaid": FLOW, "after_heading": "方法"})).unwrap();
    assert_eq!(out["checks"], json!([]));
    assert!(out["print"]["smallest_text_pt"].as_f64().unwrap() >= 5.);
    assert_eq!(out[IMAGE_KEY]["mimeType"], "image/png");
    assert!(out.get("changed_blocks").is_none());
    let text = ws.text();
    assert!(text.starts_with("# 方法\r\n\r\n正文。\r\n\r\n```excalidraw\r\n{") && text.ends_with("```\r\n\r\n# 结果\r\n"), "{text}");

    let read = ws.call("read_board", json!({"path": "a.md", "image": false})).unwrap();
    assert_eq!(read["ref"], out["ref"]);
    assert_eq!(read["mermaid"], FLOW);
    assert_eq!((&read["replaceable"], &read["edited_by_user"]), (&json!(true), &json!(false)));
    assert_eq!(read["nodes"].as_array().unwrap().len(), 3);
    assert_eq!(read["connections"].as_array().unwrap().len(), 2);
    assert!(read.get(IMAGE_KEY).is_none());

    // 照着源码改一处再整张重画
    let next = FLOW.replace("评估", "评估：F1");
    let out = ws
        .call("draw_board", json!({"path": "a.md", "mermaid": next, "ref": read["ref"], "position": "replace", "palette": "gray"}))
        .unwrap();
    assert_ne!(out["ref"], read["ref"]);
    assert_eq!(out["changed_count"], 1);
    assert_eq!(ws.text().matches("```excalidraw").count(), 1);
    let board = ws.board();
    assert!(board.elements.iter().any(|element| element.text == "评估：F1"));
    assert_eq!(board.recipe.unwrap().palette, Palette::Gray);
}

#[test]
fn boards_the_user_edited_are_not_replaced() {
    let ws = Ws::new("edited", "正文\n");
    ws.call("draw_board", json!({"path": "a.md", "mermaid": FLOW})).unwrap();
    let mut board = ws.board();
    board.elements[0].x += 40.;
    let json = file::save_compact_with_extras(&board.elements, &board.extras, render::measure);
    let edited = format!("正文\n\n{}\n", fence(&json));
    fs::write(ws.base.join("a.md"), &edited).unwrap();

    let read = ws.call("read_board", json!({"path": "a.md", "image": false})).unwrap();
    assert_eq!((&read["replaceable"], &read["edited_by_user"]), (&json!(false), &json!(true)));
    let args = |position: &str| json!({"path": "a.md", "mermaid": FLOW, "ref": read["ref"], "position": position, "image": false});
    let err = ws.call("draw_board", args("replace")).unwrap_err();
    assert_eq!(err.code, "edited_by_user");
    assert_eq!(ws.text(), edited);
    // 画在旁边可以，用户那张一个字节不变
    ws.call("draw_board", args("after")).unwrap();
    assert!(ws.text().starts_with(edited.trim_end()));

    // 两块白板：不说要哪块就列出来
    let list = ws.call("read_board", json!({"path": "a.md"})).unwrap();
    let boards = list["boards"].as_array().unwrap();
    assert_eq!(boards.len(), 2);
    assert!(boards.iter().all(|board| board["texts"][0] == "数据集"));
}

#[test]
fn bad_arguments_change_nothing() {
    let ws = Ws::new("bad", "正文\n");
    let prose = {
        let out = ws.call("read_doc", json!({"path": "a.md", "view": "blocks"})).unwrap();
        out["blocks"][0]["ref"].clone()
    };
    let cases = [
        json!({"path": "a.md", "mermaid": "not a diagram"}),
        json!({"path": "a.md", "mermaid": "pie\n \"a\" : 1"}),
        json!({"path": "a.md", "mermaid": FLOW, "position": "replace"}),
        json!({"path": "a.md", "mermaid": FLOW, "ref": prose, "position": "replace"}),
        json!({"path": "a.md", "mermaid": FLOW, "ref": prose, "position": "inside"}),
        json!({"path": "a.md", "mermaid": FLOW, "ref": prose, "after_heading": "x"}),
        json!({"path": "a.md", "mermaid": FLOW, "palette": "rainbow"}),
        json!({"path": "a.md", "mermaid": FLOW, "column_mm": 3}),
    ];
    for args in cases {
        assert_eq!(ws.call("draw_board", args.clone()).unwrap_err().code, "invalid_arguments", "{args}");
    }
    assert_eq!(ws.call("draw_board", json!({"path": "a.md", "mermaid": FLOW, "ref": "b0~00000000"})).unwrap_err().code, "stale_ref");
    assert_eq!(ws.call("read_board", json!({"path": "a.md", "ref": prose})).unwrap_err().code, "invalid_arguments");
    assert_eq!(ws.call("read_board", json!({"path": "a.md"})).unwrap()["boards"], json!([]));
    assert_eq!(ws.text(), "正文\n");
}
