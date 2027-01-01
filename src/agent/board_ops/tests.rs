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

#[test]
fn redrawing_keeps_the_look_the_user_switched_to() {
    use crate::whiteboard::figure::Untouched;
    use crate::whiteboard::interaction::editor::Editor;

    let ws = Ws::new("look", "正文\n");
    ws.call("draw_board", json!({"path": "a.md", "mermaid": FLOW, "image": false})).unwrap();
    // 用户打开白板、切成手绘、保存
    let board = ws.board();
    let untouched = Untouched::of(&board.elements, &board.extras).unwrap();
    let mut editor = Editor::new(render::measure, 1);
    editor.restore(board.elements.clone());
    editor.set_look(Look::Hand);
    let mut extras = board.extras.clone();
    untouched.keep_stamp(&editor.elements, &mut extras);
    let json = file::save_compact_with_extras(&editor.elements, &extras, render::measure);
    fs::write(ws.base.join("a.md"), format!("正文\n\n{}\n", fence(&json))).unwrap();

    let redraw = |look: Option<&str>| {
        let read = ws.call("read_board", json!({"path": "a.md", "image": false})).unwrap();
        assert_eq!(read["edited_by_user"], false);
        let mut args = json!({"path": "a.md", "mermaid": format!("{FLOW}\n C --> D[报告]"), "ref": read["ref"], "position": "replace", "image": false});
        if let Some(look) = look {
            args["look"] = json!(look);
        }
        ws.call("draw_board", args).unwrap();
        read["look"].clone()
    };
    assert_eq!(redraw(None), "hand");
    let board = ws.board();
    assert!(Look::Hand.is_on(&board.elements) && board.elements.iter().any(|element| element.text == "报告"));
    // 明确写了样式就按写的画
    redraw(Some("paper"));
    assert!(Look::Paper.is_on(&ws.board().elements));
}

#[test]
fn a_described_figure_is_drawn_read_back_and_redrawn() {
    let ws = Ws::new("figure", "正文\n");
    let figure = json!({
        "title": "图 2", "width_mm": 89,
        "nodes": [
            { "id": "RAF", "label": "RAF", "at": [0, 0] }, { "id": "MEK", "label": "MEK", "at": [1, 0], "role": "emphasis" },
            { "id": "drug", "label": "曲美替尼", "at": [1, 1], "shape": "hexagon" }
        ],
        "edges": [{ "from": "RAF", "to": "MEK" }, { "from": "drug", "to": "MEK", "kind": "inhibit" }]
    });
    let out = ws.call("draw_board", json!({"path": "a.md", "figure": figure, "image": false})).unwrap();
    assert_eq!(out["checks"], json!([]));
    assert_eq!((&out["print"]["width_mm"], &out["print"]["column_mm"]), (&json!(89.0), &json!(89)));
    let read = ws.call("read_board", json!({"path": "a.md", "image": false})).unwrap();
    assert_eq!((&read["figure"], &read["replaceable"]), (&figure, &json!(true)));
    let inhibit = read["connections"].as_array().unwrap().iter().find(|line| line["from"] == "drug").unwrap();
    assert_eq!((&inhibit["to"], &inhibit["end_head"]), (&json!("MEK"), &json!("bar")));

    // 有的客户端把对象写成文字；改了再整张重画
    let mut next = figure;
    next["nodes"][0]["label"] = json!("B-RAF");
    let args = json!({"path": "a.md", "figure": next.to_string(), "ref": read["ref"], "position": "replace", "image": false});
    ws.call("draw_board", args).unwrap();
    assert!(ws.board().elements.iter().any(|element| element.text == "B-RAF"));

    next["edges"][0]["to"] = json!("MEKK");
    let before = ws.text();
    for args in [json!({"figure": next}), json!({"figure": next, "mermaid": FLOW}), json!({"figure": "{"}), json!({})] {
        let mut args = args;
        args["path"] = json!("a.md");
        assert_eq!(ws.call("draw_board", args.clone()).unwrap_err().code, "invalid_arguments", "{args}");
    }
    let err = ws.call("draw_board", json!({"path": "a.md", "figure": next})).unwrap_err();
    assert!(err.message.contains("no node or region `MEKK`"), "{}", err.message);
    assert_eq!(ws.text(), before);
}

#[test]
fn parts_of_a_board_are_edited_even_after_the_user_changed_it() {
    let ws = Ws::new("edit", "正文\r\n");
    ws.call("draw_board", json!({"path": "a.md", "mermaid": FLOW, "image": false})).unwrap();
    let mut board = ws.board();
    let moved = board.elements.iter().position(|element| element.text == "评估").unwrap();
    board.elements[moved].y += 30.;
    let json = file::save_compact_with_extras(&board.elements, &board.extras, render::measure);
    fs::write(ws.base.join("a.md"), format!("正文\r\n\r\n{}\r\n", fence(&json).replace('\n', "\r\n"))).unwrap();

    let read = ws.call("read_board", json!({"path": "a.md", "image": false})).unwrap();
    let id = |text: &str| read["nodes"].as_array().unwrap().iter().find(|node| node["text"] == text).unwrap()["id"].clone();
    // 文档里只有一块白板，不写 ref 也行
    let out = ws
        .call("edit_board", json!({"path": "a.md", "changes": [
            {"op": "set", "id": id("模型"), "label": "新模型"},
            {"op": "add", "id": "ablation", "label": "消融实验", "next_to": id("模型"), "side": "right"},
            {"op": "connect", "from": id("模型"), "to": "ablation", "dashed": true}
        ]}))
        .unwrap();
    assert_eq!(out["checks"], json!([]));
    assert_eq!((&out["added"][0], out["added"].as_array().unwrap().len(), &out["changed_count"]), (&json!("ablation"), 2, &json!(1)));
    assert!(out[IMAGE_KEY]["data"].is_string() && out.get("changed_blocks").is_none());
    let text = ws.text();
    assert!(text.starts_with("正文\r\n\r\n```excalidraw\r\n") && text.matches("```").count() == 2);
    let after = ws.board();
    // 用户挪过的还在原处，仍算用户改过
    assert!(after.edited && after.elements.iter().any(|element| element.text == "评估" && element.y == board.elements[moved].y));
    assert!(after.elements.iter().any(|element| element.text == "新模型"));
    let next = ws.call("read_board", json!({"path": "a.md", "image": false})).unwrap();
    assert_eq!(next["ref"], out["ref"]);

    // 一条做不了就都不做；换配色、改样式不用写 changes
    let err = ws.call("edit_board", json!({"path": "a.md", "changes": [{"op": "delete", "id": "ablation"}, {"op": "delete", "id": "gone"}]})).unwrap_err();
    assert!(err.code == "invalid_arguments" && err.message.contains("change 2 (delete `gone`)"), "{}", err.message);
    assert_eq!(ws.text(), text);
    for args in [json!({}), json!({"changes": {}}), json!({"palette": "neon"}), json!({"ref": "open", "palette": "gray"})] {
        let mut args = args;
        args["path"] = json!("a.md");
        assert!(ws.call("edit_board", args.clone()).is_err(), "{args}");
    }
    assert_eq!(ws.call("edit_board", json!({"path": "a.md", "ref": read["ref"], "palette": "gray"})).unwrap_err().code, "stale_ref");
    ws.call("edit_board", json!({"path": "a.md", "ref": out["ref"], "palette": "gray", "look": "hand", "image": false})).unwrap();
    assert!(Look::Hand.is_on(&ws.board().elements));
}

#[test]
fn a_figure_can_be_added_to_an_existing_board() {
    let ws = Ws::new("add", "正文\n");
    ws.call("draw_board", json!({"path": "a.md", "mermaid": FLOW, "image": false})).unwrap();
    let before = ws.board();
    let read = ws.call("read_board", json!({"path": "a.md", "image": false})).unwrap();
    let out = ws
        .call("draw_board", json!({"path": "a.md", "mermaid": "flowchart LR\n A[重名] --> Z[新的]", "ref": read["ref"], "position": "add", "image": false}))
        .unwrap();
    assert_eq!(out["checks"], json!([]));
    let after = ws.board();
    assert_eq!(after.elements.len(), before.elements.len() + 3);
    assert!(before.elements.iter().all(|old| after.elements.iter().any(|new| new.id == old.id && new.text == old.text)));
    let renamed = out["renamed"].as_object().unwrap();
    assert!(!renamed.is_empty() && renamed.values().all(|id| after.elements.iter().any(|element| element.id == id.as_str().unwrap())));
    // 照源码重画会丢掉后加的，读的时候说明
    let read = ws.call("read_board", json!({"path": "a.md", "image": false})).unwrap();
    assert!(read["edited_since_drawn"].is_string() && read["replaceable"] == true);
}
