use super::*;
use crate::whiteboard::codec::file;
use crate::whiteboard::core::model::{Align, ArrowKind, Bind, STICKY_COLOR, STICKY_SIZE, Picture};
use crate::whiteboard::core::route;
use crate::whiteboard::core::text_edit;
use crate::whiteboard::core::model::{Color, FillStyle, handles};

/// 每个字符宽半个字号，行高 1.25 倍字号。
fn measure(text: &str, size: f32, _: crate::whiteboard::core::model::Font) -> (f32, f32) {
    let widest = text.split('\n').map(|line| line.chars().count()).max().unwrap_or(0);
    (widest as f32 * size / 2., text.split('\n').count() as f32 * size * 1.25)
}

const PLAIN: Modifiers = Modifiers { shift: false, ctrl: false };
const SHIFT: Modifiers = Modifiers { shift: true, ctrl: false };

fn editor() -> Editor {
    Editor::new(measure, 42)
}

fn drag(editor: &mut Editor, from: (f32, f32), to: (f32, f32), modifiers: Modifiers) {
    editor.pointer_down(vec2(from.0, from.1), Button::Left, modifiers, 1);
    editor.pointer_move(vec2(to.0, to.1), modifiers);
    editor.pointer_up();
}

fn draw(editor: &mut Editor, kind: Kind, from: (f32, f32), to: (f32, f32)) -> String {
    editor.set_tool(Tool::Create(kind));
    drag(editor, from, to, PLAIN);
    editor.elements.last().unwrap().id.clone()
}

fn click(editor: &mut Editor, at: (f32, f32), modifiers: Modifiers) {
    editor.pointer_down(vec2(at.0, at.1), Button::Left, modifiers, 1);
    editor.pointer_up();
}

#[test]
fn dragging_a_shape_tool_creates_and_selects_the_shape() {
    let mut editor = editor();
    let id = draw(&mut editor, Kind::Rectangle, (150., 120.), (50., 40.));
    let rect = editor.element(&id).unwrap();
    assert_eq!(rect.bounds(), Rect { x: 50., y: 40., w: 100., h: 80. });
    assert_eq!(editor.selected, vec![id]);
    assert_eq!(editor.tool, Tool::Select);
    assert!(editor.can_undo());
}

#[test]
fn clicking_without_dragging_creates_nothing() {
    let mut editor = editor();
    editor.set_tool(Tool::Create(Kind::Ellipse));
    click(&mut editor, (50., 50.), PLAIN);
    assert!(editor.elements.is_empty());
    assert!(!editor.can_undo());
    assert_eq!(editor.tool, Tool::Create(Kind::Ellipse));
}

#[test]
fn shift_makes_squares_and_snaps_lines() {
    let mut editor = editor();
    editor.set_tool(Tool::Create(Kind::Rectangle));
    drag(&mut editor, (0., 0.), (100., 40.), SHIFT);
    assert_eq!(editor.elements[0].bounds(), Rect { x: 0., y: 0., w: 100., h: 100. });
    editor.set_tool(Tool::Create(Kind::Line));
    drag(&mut editor, (0., 0.), (100., 6.), SHIFT);
    assert!(editor.elements[1].points[1].y.abs() < 0.001);
}

#[test]
fn ids_and_seeds_are_unique() {
    let mut editor = editor();
    let first = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
    let second = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
    assert_ne!(first, second);
    assert_eq!(first.len(), ID_LENGTH);
    assert_ne!(editor.elements[0].seed, editor.elements[1].seed);
}

#[test]
fn freehand_collects_points_and_keeps_the_tool() {
    let mut editor = editor();
    editor.set_tool(Tool::Create(Kind::Draw));
    editor.pointer_down(vec2(10., 10.), Button::Left, PLAIN, 1);
    for step in 1..=5 {
        editor.pointer_move(vec2(10. + step as f32 * 10., 10.), PLAIN);
    }
    // 离上一个点太近的不记
    editor.pointer_move(vec2(60.5, 10.), PLAIN);
    editor.pointer_up();
    assert_eq!(editor.elements[0].points.len(), 6);
    assert_eq!(editor.elements[0].width, 50.);
    assert_eq!(editor.tool, Tool::Create(Kind::Draw));
}

#[test]
fn clicking_selects_the_top_element_and_empty_space_deselects() {
    let mut editor = editor();
    let below = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 100.));
    let above = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 100.));
    click(&mut editor, (400., 400.), PLAIN);
    assert!(editor.selected.is_empty());
    click(&mut editor, (0., 50.), PLAIN);
    assert_eq!(editor.selected, vec![above.clone()]);
    editor.reorder(Order::Back);
    click(&mut editor, (400., 400.), PLAIN);
    click(&mut editor, (0., 50.), PLAIN);
    assert_eq!(editor.selected, vec![below]);
}

#[test]
fn shift_click_toggles_and_marquee_selects_what_it_contains() {
    let mut editor = editor();
    let first = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
    let second = draw(&mut editor, Kind::Rectangle, (100., 0.), (150., 50.));
    let third = draw(&mut editor, Kind::Rectangle, (300., 0.), (350., 50.));
    click(&mut editor, (100., 25.), PLAIN);
    click(&mut editor, (0., 25.), SHIFT);
    assert_eq!(editor.selected, vec![second.clone(), first.clone()]);
    click(&mut editor, (100., 25.), SHIFT);
    assert_eq!(editor.selected, vec![first.clone()]);
    click(&mut editor, (500., 500.), PLAIN);
    drag(&mut editor, (-20., -20.), (200., 100.), PLAIN);
    assert_eq!(editor.selected, vec![first, second]);
    assert!(!editor.is_selected(&third));
    assert!(editor.marquee().is_none());
}

#[test]
fn dragging_moves_the_whole_selection_and_undo_restores_it() {
    let mut editor = editor();
    draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
    draw(&mut editor, Kind::Ellipse, (100., 0.), (150., 50.));
    editor.select_all();
    // 在两个元素之间的空白处按下也能拖动
    drag(&mut editor, (75., 25.), (95., 65.), PLAIN);
    assert_eq!((editor.elements[0].x, editor.elements[0].y), (20., 40.));
    assert_eq!((editor.elements[1].x, editor.elements[1].y), (120., 40.));
    editor.undo();
    assert_eq!((editor.elements[0].x, editor.elements[1].x), (0., 100.));
    editor.redo();
    assert_eq!(editor.elements[1].y, 40.);
}

#[test]
fn a_click_that_changes_nothing_is_not_an_undo_step() {
    let mut editor = editor();
    draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
    editor.undo();
    editor.redo();
    click(&mut editor, (0., 25.), PLAIN);
    editor.undo();
    assert!(editor.elements.is_empty());
    assert!(!editor.can_undo());
}

#[test]
fn handles_resize_rotate_and_move_endpoints() {
    let mut editor = editor();
    let rect = draw(&mut editor, Kind::Rectangle, (100., 100.), (200., 160.));
    // 右下角的手柄在元素外 5 像素
    drag(&mut editor, (205., 165.), (305., 225.), PLAIN);
    assert_eq!(editor.element(&rect).unwrap().bounds(), Rect { x: 100., y: 100., w: 200., h: 120. });
    assert_eq!(editor.hover(vec2(200., 73.)), Hover::Handle(Handle::Rotate, 0.));
    drag(&mut editor, (200., 73.), (400., 160.), PLAIN);
    assert!((editor.element(&rect).unwrap().angle - std::f32::consts::FRAC_PI_2).abs() < 0.001);

    let line = draw(&mut editor, Kind::Line, (0., 300.), (100., 300.));
    drag(&mut editor, (100., 300.), (100., 400.), PLAIN);
    assert_eq!(editor.element(&line).unwrap().absolute_points(), vec![vec2(0., 300.), vec2(100., 400.)]);
    drag(&mut editor, (0., 300.), (50., 350.), PLAIN);
    assert_eq!(editor.element(&line).unwrap().absolute_points(), vec![vec2(50., 350.), vec2(100., 400.)]);
}

#[test]
fn eraser_removes_what_it_passes_over_on_release() {
    let mut editor = editor();
    draw(&mut editor, Kind::Line, (0., 0.), (0., 100.));
    draw(&mut editor, Kind::Line, (50., 0.), (50., 100.));
    let kept = draw(&mut editor, Kind::Line, (300., 0.), (300., 100.));
    editor.set_tool(Tool::Eraser);
    editor.pointer_down(vec2(-20., 50.), Button::Left, PLAIN, 1);
    editor.pointer_move(vec2(0., 50.), PLAIN);
    editor.pointer_move(vec2(50., 50.), PLAIN);
    assert_eq!(editor.erasing().len(), 2);
    assert_eq!(editor.elements.len(), 3);
    editor.pointer_up();
    assert_eq!(editor.elements.len(), 1);
    assert_eq!(editor.elements[0].id, kept);
    editor.undo();
    assert_eq!(editor.elements.len(), 3);
}

#[test]
fn escape_cancels_the_drag_then_the_tool_then_the_selection() {
    let mut editor = editor();
    let id = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
    editor.pointer_down(vec2(0., 25.), Button::Left, PLAIN, 1);
    editor.pointer_move(vec2(200., 25.), PLAIN);
    editor.escape();
    assert_eq!(editor.element(&id).unwrap().x, 0.);
    assert!(!editor.is_dragging());
    editor.set_tool(Tool::Eraser);
    editor.escape();
    assert_eq!(editor.tool, Tool::Select);
    editor.select_all();
    editor.escape();
    assert!(editor.selected.is_empty());
}

#[test]
fn text_tool_types_measures_and_commits() {
    let mut editor = editor();
    editor.set_tool(Tool::Create(Kind::Text));
    click(&mut editor, (100., 100.), PLAIN);
    assert_eq!(editor.tool, Tool::Select);
    editor.insert_text("ab");
    editor.replace_text(None, "zhong", true);
    editor.replace_text(None, "中", false);
    editor.insert_text("\r\nc");
    let (content, edit) = editor.editing_text().unwrap();
    assert_eq!((content, edit.cursor, edit.marked.clone()), ("ab中\nc", 7, None));
    let (top, bottom, _) = editor.caret().unwrap();
    // 第二行，一个字符之后；点击位置是第一行的中间
    assert_eq!((top, bottom), (vec2(110., 112.5), vec2(110., 137.5)));
    editor.move_cursor(text_edit::line_start, false);
    editor.delete_backward();
    editor.delete_forward();
    editor.move_horizontal(false, false);
    editor.commit_text();
    let text = &editor.elements[0];
    assert_eq!(text.text, "ab中");
    assert_eq!((text.width, text.height), (30., 25.));
    assert_eq!(editor.selected, vec![text.id.clone()]);
    editor.undo();
    assert!(editor.elements.is_empty());
}

#[test]
fn empty_text_is_dropped_and_double_click_edits_existing_text() {
    let mut editor = editor();
    editor.pointer_down(vec2(10., 10.), Button::Left, PLAIN, 2);
    assert!(editor.editing.is_some());
    editor.insert_text("  ");
    editor.escape();
    assert!(editor.elements.is_empty() && !editor.can_undo());

    editor.pointer_down(vec2(10., 10.), Button::Left, PLAIN, 2);
    editor.insert_text("hi");
    click(&mut editor, (300., 300.), PLAIN);
    assert_eq!(editor.elements[0].text, "hi");
    editor.pointer_down(vec2(12., 10.), Button::Left, PLAIN, 2);
    // 双击已有的文字：全部选中，光标在末尾
    let edit = editor.editing_text().unwrap().1;
    assert_eq!((edit.selection(), edit.cursor), (0..2, 2));
    editor.move_cursor(text_edit::text_end, false);
    editor.insert_text("!");
    editor.commit_text();
    assert_eq!(editor.elements[0].text, "hi!");
    editor.undo();
    assert_eq!(editor.elements[0].text, "hi");
}

/// 真实的双击：按下、松开、再按下（第 2 次）、松开，然后才打字
fn double_click(editor: &mut Editor, at: (f32, f32)) {
    click(editor, at, PLAIN);
    editor.pointer_down(vec2(at.0, at.1), Button::Left, PLAIN, 2);
    editor.pointer_up();
}

#[test]
fn text_typed_after_a_real_double_click_is_one_undo_step() {
    let mut editor = editor();
    let id = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
    let steps = editor.undo.len();
    double_click(&mut editor, (50., 30.));
    assert_eq!(editor.undo.len(), steps);
    editor.insert_text("ab");
    click(&mut editor, (400., 400.), PLAIN);
    assert_eq!(editor.element(&id).unwrap().text, "ab");
    assert_eq!(editor.undo.len(), steps + 1);
    editor.undo();
    assert_eq!(editor.element(&id).unwrap().text, "");
    editor.redo();
    assert_eq!(editor.element(&id).unwrap().text, "ab");

    // 双击空白处新写一段：整段一步撤销；什么都没写就不留撤销步骤
    double_click(&mut editor, (300., 300.));
    editor.insert_text("new");
    editor.commit_text();
    assert_eq!((editor.elements.len(), editor.undo.len()), (2, steps + 2));
    editor.undo();
    assert_eq!((editor.elements.len(), editor.undo.len()), (1, steps + 1));
    double_click(&mut editor, (300., 300.));
    editor.escape();
    assert_eq!((editor.elements.len(), editor.undo.len()), (1, steps + 1));
}

#[test]
fn a_shape_that_grows_with_its_text_takes_its_arrow_along() {
    let mut editor = editor();
    let shape = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 40.));
    let arrow = draw(&mut editor, Kind::Arrow, (50., 200.), (50., 42.));
    assert!(editor.element(&arrow).unwrap().end_bind.is_some());
    double_click(&mut editor, (20., 20.));
    editor.insert_text("a\nb\nc\nd\ne");
    editor.commit_text();
    let bottom = editor.element(&shape).unwrap().bounds();
    let end = *editor.element(&arrow).unwrap().absolute_points().last().unwrap();
    assert!(bottom.h > 60., "{bottom:?}");
    assert!(end.y >= bottom.y + bottom.h, "{end:?} {bottom:?}");
}

/// 写一段文字并结束编辑，返回它的 id。文字从 (100, 87.5) 开始，每个字宽 10、行高 25。
fn written(editor: &mut Editor, text: &str) -> String {
    editor.set_tool(Tool::Create(Kind::Text));
    click(editor, (100., 100.), PLAIN);
    editor.insert_text(text);
    editor.commit_text();
    editor.elements.last().unwrap().id.clone()
}

fn editing(editor: &Editor) -> (String, TextEdit) {
    let (content, edit) = editor.editing_text().unwrap();
    (content.to_string(), edit.clone())
}

#[test]
fn typing_replaces_the_selection_that_double_click_made() {
    let mut editor = editor();
    written(&mut editor, "hello");
    editor.pointer_down(vec2(120., 100.), Button::Left, PLAIN, 2);
    assert_eq!(editing(&editor).1.selection(), 0..5);
    editor.insert_text("中");
    assert_eq!(editing(&editor).0, "中");
    // 选中一段以后退格删掉整段
    editor.select_all_text();
    editor.delete_backward();
    assert_eq!(editing(&editor).0, "");
    editor.insert_text("abc def");
    editor.move_cursor(text_edit::text_start, false);
    editor.move_cursor(text_edit::next_word, true);
    // 和 Windows 一样，Ctrl+Shift+右 连同后面的空格一起选中
    assert_eq!(editor.selected_text().as_deref(), Some("abc "));
    editor.delete_forward();
    assert_eq!(editing(&editor).0, "def");
}

#[test]
fn clicking_inside_edited_text_moves_the_caret_instead_of_ending_the_edit() {
    let mut editor = editor();
    written(&mut editor, "hello\nworld");
    editor.pointer_down(vec2(120., 100.), Button::Left, PLAIN, 2);
    // 单击第二行第三个字后面：光标过去，选区收起来，编辑没有结束
    click(&mut editor, (131., 120.), PLAIN);
    let (_, edit) = editing(&editor);
    assert_eq!((edit.cursor, edit.has_selection()), (9, false));
    // 按着 Shift 再点第一行开头：选到那里
    click(&mut editor, (99., 95.), SHIFT);
    assert_eq!(editing(&editor).1.selection(), 0..9);
    // 双击选词，三击选一整行
    editor.pointer_down(vec2(122., 120.), Button::Left, PLAIN, 2);
    assert_eq!(editor.selected_text().as_deref(), Some("world"));
    editor.pointer_down(vec2(122., 95.), Button::Left, PLAIN, 3);
    assert_eq!(editor.selected_text().as_deref(), Some("hello"));
    // 点到文字外面才结束编辑
    click(&mut editor, (400., 400.), PLAIN);
    assert!(editor.editing.is_none());
    assert_eq!(editor.elements.last().unwrap().text, "hello\nworld");
}

#[test]
fn dragging_across_edited_text_selects_it() {
    let mut editor = editor();
    written(&mut editor, "hello\nworld");
    editor.pointer_down(vec2(120., 100.), Button::Left, PLAIN, 2);
    editor.pointer_down(vec2(111., 95.), Button::Left, PLAIN, 1);
    assert!(editor.selecting_text());
    editor.pointer_move(vec2(500., 120.), PLAIN);
    editor.pointer_up();
    assert!(!editor.selecting_text());
    assert_eq!(editor.selected_text().as_deref(), Some("ello\nworld"));
    // 选字不记撤销，编辑还在
    assert!(editor.editing.is_some());
}

#[test]
fn arrow_keys_collapse_extend_and_move_between_lines() {
    let mut editor = editor();
    written(&mut editor, "hello\nhi\nworld");
    editor.pointer_down(vec2(120., 100.), Button::Left, PLAIN, 2);
    // 全选时按左键回到开头，按右键到末尾
    editor.move_horizontal(false, false);
    assert_eq!(editing(&editor).1.cursor, 0);
    editor.move_cursor(text_edit::line_end, false);
    assert_eq!(editing(&editor).1.cursor, 5);
    // 往下一行：hi 只有两个字，停在行尾；再往下回到第 5 列
    editor.move_vertical(true, false);
    assert_eq!(editing(&editor).1.cursor, 8);
    editor.move_vertical(true, true);
    assert_eq!(editing(&editor).1.cursor, 14);
    assert_eq!(editor.selected_text().as_deref(), Some("\nworld"));
    // 最后一行再往下到结尾，第一行再往上到开头
    editor.move_horizontal(true, false);
    editor.move_horizontal(false, false);
    assert_eq!(editing(&editor).1.cursor, 13);
    editor.move_vertical(true, false);
    assert_eq!(editing(&editor).1.cursor, 14);
    editor.move_vertical(false, false);
    editor.move_vertical(false, false);
    editor.move_vertical(false, false);
    assert_eq!(editing(&editor).1.cursor, 0);
    editor.move_horizontal(true, true);
    editor.move_horizontal(true, true);
    assert_eq!(editor.selected_text().as_deref(), Some("he"));
    editor.move_horizontal(true, false);
    assert_eq!((editing(&editor).1.cursor, editing(&editor).1.has_selection()), (2, false));
}

#[test]
fn text_selection_has_quads_only_when_something_is_selected() {
    let mut editor = editor();
    written(&mut editor, "hello");
    editor.pointer_down(vec2(120., 100.), Button::Left, PLAIN, 2);
    let (_, quads) = editor.text_selection().unwrap();
    assert_eq!(quads.len(), 1);
    assert_eq!((quads[0][0], quads[0][2]), (vec2(100., 87.5), vec2(150., 112.5)));
    editor.move_horizontal(true, false);
    assert!(editor.text_selection().is_none());
    assert!(editor.caret().is_some());
}

#[test]
fn style_changes_apply_to_the_selection_and_to_new_elements() {
    let mut editor = editor();
    let first = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
    editor.set_style(|style| style.background = Some(Color(0xff, 0xc9, 0xc9)));
    editor.set_style(|style| style.fill = FillStyle::Solid);
    assert_eq!(editor.element(&first).unwrap().style.fill, FillStyle::Solid);
    assert_eq!(editor.shown_style().background, Some(Color(0xff, 0xc9, 0xc9)));
    let second = draw(&mut editor, Kind::Ellipse, (100., 0.), (150., 50.));
    assert_eq!(editor.element(&second).unwrap().style.fill, FillStyle::Solid);
    editor.undo();
    editor.undo();
    assert_eq!(editor.element(&first).unwrap().style.fill, FillStyle::Hachure);
    assert!(editor.subjects().is_empty());
    editor.set_tool(Tool::Create(Kind::Arrow));
    assert_eq!(editor.subjects().iter().map(|subject| subject.kind).collect::<Vec<_>>(), vec![Kind::Arrow]);
}

#[test]
fn a_shared_style_is_known_only_when_the_selection_agrees() {
    let mut editor = editor();
    let shape = |subject: &Subject| subject.kind.is_shape();
    let any = |_: &Subject| true;
    // 没有东西有这一项
    assert_eq!(shared_style(&editor.subjects(), shape, |style| style.roughness), None);
    // 只选了工具时是新元素会用的样式
    editor.set_tool(Tool::Create(Kind::Rectangle));
    assert_eq!(shared_style(&editor.subjects(), shape, |style| style.roughness), Some(Some(1)));
    draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
    draw(&mut editor, Kind::Ellipse, (100., 0.), (150., 50.));
    let line = draw(&mut editor, Kind::Line, (200., 0.), (250., 50.));
    editor.set_style(|style| style.roughness = 0);
    editor.set_head(true, Some(Head::Bar));
    editor.select_all();
    // 线条不一样，但只问图形时不算它
    assert_eq!(shared_style(&editor.subjects(), any, |style| style.roughness), Some(None));
    assert_eq!(shared_style(&editor.subjects(), shape, |style| style.roughness), Some(Some(1)));
    assert_eq!(editor.shown_head(true), Some(Some(Head::Bar)));
    draw(&mut editor, Kind::Arrow, (300., 0.), (350., 50.));
    editor.set_head(true, None);
    editor.select_all();
    assert_eq!((editor.shown_head(true), editor.shown_head(false)), (None, Some(None)));
    // 改一次就都一样了
    editor.set_style(|style| style.roughness = 2);
    assert_eq!(shared_style(&editor.subjects(), any, |style| style.roughness), Some(Some(2)));
    assert_eq!(editor.element(&line).unwrap().style.roughness, 2);
}

#[test]
fn only_things_with_text_have_a_font() {
    let mut editor = editor();
    let lettered = |editor: &Editor| editor.subjects().iter().any(|subject| subject.lettered);
    for (kind, expected) in [(Kind::Rectangle, false), (Kind::Frame, false), (Kind::Text, true), (Kind::Sticky, true)] {
        editor.set_tool(Tool::Create(kind));
        assert_eq!(lettered(&editor), expected, "{kind:?}");
    }
    let id = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 100.));
    assert!(!lettered(&editor));
    // 开始往里写字就能选字体了，写完留着
    editor.edit_text(&id);
    assert!(lettered(&editor));
    editor.insert_text("字");
    editor.commit_text();
    editor.selected = vec![id];
    assert!(lettered(&editor));
}

#[test]
fn font_size_change_remeasures_text() {
    let mut editor = editor();
    editor.paste("hello\r\n");
    assert_eq!((editor.elements[0].text.as_str(), editor.elements[0].width), ("hello", 50.));
    editor.set_style(|style| style.font_size = 40.);
    assert_eq!((editor.elements[0].width, editor.elements[0].height), (100., 50.));
}

#[test]
fn duplicate_delete_and_nudge_work_on_the_selection() {
    let mut editor = editor();
    let original = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
    editor.duplicate_selected();
    assert_eq!(editor.elements.len(), 2);
    let copy = editor.selected[0].clone();
    assert_ne!(copy, original);
    assert_eq!(editor.element(&copy).unwrap().x, DUPLICATE_OFFSET);
    editor.nudge(vec2(-2., 0.));
    assert_eq!(editor.element(&copy).unwrap().x, DUPLICATE_OFFSET - 2.);
    editor.delete_selected();
    assert_eq!(editor.elements.len(), 1);
    assert!(editor.selected.is_empty());
    editor.undo();
    assert_eq!(editor.elements.len(), 2);
}

#[test]
fn reorder_moves_one_step_or_all_the_way() {
    let mut editor = editor();
    let ids: Vec<String> = (0..4)
        .map(|index| draw(&mut editor, Kind::Rectangle, (index as f32 * 100., 0.), (index as f32 * 100. + 50., 50.)))
        .collect();
    let order = |editor: &Editor| -> Vec<usize> {
        editor.elements.iter().map(|element| ids.iter().position(|id| *id == element.id).unwrap()).collect()
    };
    editor.selected = vec![ids[0].clone()];
    editor.reorder(Order::Forward);
    assert_eq!(order(&editor), [1, 0, 2, 3]);
    editor.reorder(Order::Front);
    assert_eq!(order(&editor), [1, 2, 3, 0]);
    editor.reorder(Order::Backward);
    assert_eq!(order(&editor), [1, 2, 0, 3]);
    editor.reorder(Order::Back);
    assert_eq!(order(&editor), [0, 1, 2, 3]);
}

#[test]
fn copy_and_paste_puts_new_elements_under_the_pointer() {
    let mut editor = editor();
    let original = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
    let copied = editor.copy().unwrap();
    editor.pointer_move(vec2(500., 300.), PLAIN);
    editor.paste(&copied);
    assert_eq!(editor.elements.len(), 2);
    let pasted = &editor.elements[1];
    assert_ne!(pasted.id, original);
    assert_eq!(pasted.center(), vec2(500., 300.));
    assert_eq!(editor.selected, vec![pasted.id.clone()]);
    editor.selected.clear();
    assert!(editor.copy().is_none());
    editor.paste("   ");
    assert_eq!(editor.elements.len(), 2);
}

#[test]
fn panning_and_zooming_keep_the_scene_coordinates() {
    let mut editor = editor();
    editor.zoom_to(2., vec2(100., 100.));
    assert_eq!(editor.camera.to_scene(vec2(100., 100.)), vec2(100., 100.));
    editor.pointer_down(vec2(0., 0.), Button::Middle, PLAIN, 1);
    assert!(editor.is_panning());
    editor.pointer_move(vec2(40., 20.), PLAIN);
    editor.pointer_up();
    assert_eq!(editor.camera.to_screen(vec2(100., 100.)), vec2(140., 120.));
    // 缩放后画出来的图形仍然落在鼠标经过的画布位置
    let id = draw(&mut editor, Kind::Rectangle, (140., 120.), (240., 220.));
    assert_eq!(editor.element(&id).unwrap().bounds(), Rect { x: 100., y: 100., w: 50., h: 50. });
    editor.zoom_to(1000., vec2(0., 0.));
    assert_eq!(editor.camera.zoom, MAX_ZOOM);
    editor.space = true;
    editor.pointer_down(vec2(0., 0.), Button::Left, PLAIN, 1);
    assert!(editor.is_panning());
}

#[test]
fn fit_centers_the_content_without_enlarging_it() {
    let mut editor = editor();
    draw(&mut editor, Kind::Rectangle, (1000., 1000.), (3000., 2000.));
    editor.fit(vec2(1096., 596.));
    assert!((editor.camera.zoom - 0.499).abs() < 0.01);
    let center = editor.camera.to_screen(vec2(2000., 1500.));
    assert!((center - vec2(548., 298.)).length() < 0.5);
    editor.clear();
    editor.fit(vec2(800., 600.));
    assert_eq!(editor.camera, Camera::default());
}

#[test]
fn opening_a_file_replaces_everything_and_can_be_undone() {
    let mut editor = editor();
    let old = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
    let loaded = file::load(&file::save(&[crate::whiteboard::core::model::tests::element(Kind::Ellipse, 5., 5., 20., 20.)], measure)).unwrap();
    editor.replace_all(loaded.elements);
    assert_eq!(editor.elements.len(), 1);
    assert!(editor.selected.is_empty());
    editor.undo();
    assert_eq!(editor.elements[0].id, old);
}

#[test]
fn history_is_limited() {
    let mut editor = editor();
    for index in 0..HISTORY_LIMIT + 5 {
        draw(&mut editor, Kind::Rectangle, (0., 0.), (50. + index as f32, 50.));
    }
    assert_eq!(editor.undo.len(), HISTORY_LIMIT);
}

fn tidy(editor: &mut Editor) {
    editor.set_style(|style| style.roughness = 0);
}

#[test]
fn tidy_arrows_snap_to_shapes_and_follow_them() {
    let mut editor = editor();
    tidy(&mut editor);
    let left = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
    let right = draw(&mut editor, Kind::Rectangle, (300., 0.), (400., 60.));
    // 起点、终点都只是靠近边的中点
    let arrow = draw(&mut editor, Kind::Arrow, (104., 33.), (296., 27.));
    let found = editor.element(&arrow).unwrap().clone();
    assert_eq!(found.start_bind.as_ref().map(|bind| bind.id.as_str()), Some(left.as_str()));
    assert_eq!(found.end_bind.as_ref().map(|bind| bind.id.as_str()), Some(right.as_str()));
    assert_eq!(found.absolute_points(), vec![vec2(100., 30.), vec2(300., 30.)]);
    // 拖走右边的矩形，箭头的终点跟着走
    click(&mut editor, (320., 0.), PLAIN);
    drag(&mut editor, (320., 0.), (320., 100.), PLAIN);
    assert_eq!(editor.element(&arrow).unwrap().absolute_points(), vec![vec2(100., 30.), vec2(300., 130.)]);
    editor.undo();
    assert_eq!(editor.element(&arrow).unwrap().absolute_points(), vec![vec2(100., 30.), vec2(300., 30.)]);
}

#[test]
fn hand_drawn_arrows_snap_too_unless_shift_is_held() {
    let mut editor = editor();
    let shape = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
    assert_eq!(editor.style.roughness, 1);
    let arrow = draw(&mut editor, Kind::Arrow, (104., 33.), (250., 80.));
    let found = editor.element(&arrow).unwrap();
    assert_eq!(found.start_bind.as_ref().map(|bind| bind.id.as_str()), Some(shape.as_str()));
    assert_eq!(found.absolute_points()[0], vec2(100., 30.));
    // 按住 Shift 拖端点：不往形状上连
    editor.selected = vec![arrow.clone()];
    drag(&mut editor, (250., 80.), (104., 30.), SHIFT);
    assert!(editor.element(&arrow).unwrap().end_bind.is_none());
}

fn elbow(editor: &mut Editor) {
    editor.set_arrow(ArrowKind::Elbow);
}

#[test]
fn elbow_arrows_turn_at_right_angles_and_go_around_shapes() {
    let mut editor = editor();
    let left = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
    let right = draw(&mut editor, Kind::Rectangle, (400., 200.), (500., 260.));
    elbow(&mut editor);
    let arrow = draw(&mut editor, Kind::Arrow, (102., 30.), (398., 230.));
    let found = editor.element(&arrow).unwrap().clone();
    assert_eq!(found.style.arrow, ArrowKind::Elbow);
    assert_eq!(found.absolute_points(), vec![vec2(100., 30.), vec2(250., 30.), vec2(250., 230.), vec2(400., 230.)]);
    assert_eq!(found.start_bind.as_ref().map(|bind| bind.id.as_str()), Some(left.as_str()));
    assert_eq!(found.end_bind.as_ref().map(|bind| bind.id.as_str()), Some(right.as_str()));
    // 两端能拖，三段中间各有一个圆点
    let kinds: Vec<Handle> = handles(&found, 1.).into_iter().map(|(handle, _)| handle).collect();
    assert_eq!(kinds, vec![Handle::Point(0), Handle::Point(3), Handle::Segment(0, true), Handle::Segment(1, false), Handle::Segment(2, true)]);

    // 在路上放一个形状，连线自己绕开
    let wall = draw(&mut editor, Kind::Rectangle, (220., 80.), (280., 180.));
    let area = editor.element(&wall).unwrap().aabb();
    let rerouted = editor.element(&arrow).unwrap().absolute_points();
    assert!(route::orthogonal(&rerouted), "{rerouted:?}");
    assert!(!route::blocked(&rerouted, &[area]), "{rerouted:?}");
    // 把挡路的拖走，在同一次拖动里连线回到原来的走法
    click(&mut editor, (220., 100.), PLAIN);
    drag(&mut editor, (220., 100.), (220., 600.), PLAIN);
    assert_eq!(editor.element(&arrow).unwrap().absolute_points(), found.absolute_points());

    // 拖动连着的形状，连线跟着重新找路
    click(&mut editor, (400., 220.), PLAIN);
    drag(&mut editor, (400., 220.), (400., 20.), PLAIN);
    assert_eq!(editor.element(&arrow).unwrap().absolute_points(), vec![vec2(100., 30.), vec2(400., 30.)]);
}

/// 左右两个形状，中间一条 Z 字折线：(100,30) → (250,30) → (250,230) → (400,230)。
fn zigzag(editor: &mut Editor) -> (String, String, String) {
    let left = draw(editor, Kind::Rectangle, (0., 0.), (100., 60.));
    let right = draw(editor, Kind::Rectangle, (400., 200.), (500., 260.));
    elbow(editor);
    let arrow = draw(editor, Kind::Arrow, (102., 30.), (398., 230.));
    (left, right, arrow)
}

#[test]
fn a_line_dragged_along_with_both_shapes_keeps_its_way() {
    let mut editor = editor();
    let (left, right, arrow) = zigzag(&mut editor);
    let wall = draw(&mut editor, Kind::Rectangle, (760., 80.), (800., 180.));
    let area = editor.element(&wall).unwrap().aabb();
    // 导入的图表会这样：拐弯不在正中间，字也不在一半的地方
    let own = [vec2(100., 30.), vec2(180., 30.), vec2(180., 230.), vec2(400., 230.)];
    let line = editor.element_mut(&arrow).unwrap();
    line.set_absolute_points(&own);
    line.label_at = 0.2;
    editor.selected = vec![left, right, arrow.clone()];
    editor.pointer_down(vec2(0., 20.), Button::Left, PLAIN, 1);
    // 路上压到别的形状时先绕开
    editor.pointer_move(vec2(600., 20.), PLAIN);
    let around = editor.element(&arrow).unwrap().absolute_points();
    assert!(!route::blocked(&around, &[area]), "{around:?}");
    // 过去之后恢复原来的走法，字也回到原来的地方
    editor.pointer_move(vec2(1200., 70.), PLAIN);
    editor.pointer_up();
    let moved = editor.element(&arrow).unwrap();
    assert_eq!(moved.absolute_points(), own.map(|point| point + vec2(1200., 50.)));
    assert_eq!(moved.label_at, 0.2);
}

fn line(editor: &Editor, id: &str) -> (Vec<Vec2>, Vec<usize>) {
    let element = editor.element(id).unwrap();
    (element.absolute_points(), element.fixed.clone())
}

#[test]
fn dragging_the_dot_on_an_elbow_segment_moves_that_segment() {
    let mut editor = editor();
    let (_, _, arrow) = zigzag(&mut editor);
    // 竖段中间的圆点在 (250,130)：横着拖，指针是左右的
    assert_eq!(editor.hover(vec2(250., 130.)), Hover::Handle(Handle::Segment(1, false), 0.));
    drag(&mut editor, (250., 130.), (180., 140.), PLAIN);
    assert_eq!(line(&editor, &arrow), (vec![vec2(100., 30.), vec2(180., 30.), vec2(180., 230.), vec2(400., 230.)], vec![1]));
    assert!(editor.can_undo());
    editor.undo();
    assert_eq!(line(&editor, &arrow).1, Vec::<usize>::new());
    // 只是点一下不动：什么都不变，也不固定
    editor.redo();
    let before = line(&editor, &arrow);
    click(&mut editor, (180., 130.), PLAIN);
    assert_eq!(line(&editor, &arrow), before);
}

#[test]
fn dragging_the_first_segment_steps_out_of_the_shape_before_bending() {
    let mut editor = editor();
    let (_, _, arrow) = zigzag(&mut editor);
    // 第一段从左边的形状出来：往上拖，先伸出 32 再拐上去
    drag(&mut editor, (175., 30.), (175., -40.), PLAIN);
    assert_eq!(
        line(&editor, &arrow),
        (vec![vec2(100., 30.), vec2(132., 30.), vec2(132., -40.), vec2(250., -40.), vec2(250., 230.), vec2(400., 230.)], vec![2])
    );
    // 拖到离原来的高度很近时吸回去，加出来的拐弯没了
    drag(&mut editor, (191., -40.), (191., 33.), PLAIN);
    assert_eq!(line(&editor, &arrow), (vec![vec2(100., 30.), vec2(250., 30.), vec2(250., 230.), vec2(400., 230.)], vec![]));
}

#[test]
fn a_fixed_segment_stays_put_while_the_shapes_move() {
    let mut editor = editor();
    let (left, _, arrow) = zigzag(&mut editor);
    drag(&mut editor, (250., 130.), (180., 130.), PLAIN);
    // 左边的形状往下挪 40：竖段还在 x = 180，只有第一段跟着下来
    click(&mut editor, (25., 0.), PLAIN);
    assert_eq!(editor.selected, vec![left.clone()]);
    drag(&mut editor, (50., 30.), (50., 70.), PLAIN);
    assert_eq!(line(&editor, &arrow), (vec![vec2(100., 70.), vec2(180., 70.), vec2(180., 230.), vec2(400., 230.)], vec![1]));
    // 挪到竖段右边去：线从形状右边出来，绕到下面再回到 x = 180；同一次拖回来，绕的弯又没了
    editor.pointer_down(vec2(50., 70.), Button::Left, PLAIN, 1);
    editor.pointer_move(vec2(250., 70.), PLAIN);
    let (around, fixed) = line(&editor, &arrow);
    assert!(route::orthogonal(&around) && around.len() > 4, "{around:?}");
    assert_eq!((around[fixed[0]].x, around[fixed[0] + 1].x), (180., 180.), "{around:?}");
    assert!(around[1].x > 300., "{around:?}");
    editor.pointer_move(vec2(50., 70.), PLAIN);
    editor.pointer_up();
    assert_eq!(line(&editor, &arrow), (vec![vec2(100., 70.), vec2(180., 70.), vec2(180., 230.), vec2(400., 230.)], vec![1]));
    // 两个形状和线一起拖：整条线平移，固定的段也跟着
    editor.select_all();
    drag(&mut editor, (50., 70.), (50., 170.), PLAIN);
    assert_eq!(line(&editor, &arrow).0, vec![vec2(100., 170.), vec2(180., 170.), vec2(180., 330.), vec2(400., 330.)]);
}

#[test]
fn dragging_an_elbow_end_follows_the_pointer_over_several_moves() {
    let mut editor = editor();
    let (_, _, arrow) = zigzag(&mut editor);
    drag(&mut editor, (250., 130.), (180., 130.), PLAIN);
    // 按住终点，先拖到右边形状的上边，再沿上边挪：中途点数会变，拖的还是终点
    editor.pointer_down(vec2(400., 230.), Button::Left, PLAIN, 1);
    editor.pointer_move(vec2(450., 203.), PLAIN);
    editor.pointer_move(vec2(470., 203.), PLAIN);
    editor.pointer_move(vec2(480., 140.), PLAIN);
    editor.pointer_up();
    let (points, fixed) = line(&editor, &arrow);
    assert!(route::orthogonal(&points), "{points:?}");
    assert_eq!(points.last(), Some(&vec2(480., 140.)), "{points:?}");
    assert_eq!((points[fixed[0]].x, points[fixed[0] + 1].x), (180., 180.), "{points:?}");
    // 没固定过的折线也一样：直的两点折线拖歪
    let mut plain = Editor::new(measure, 7);
    elbow(&mut plain);
    let arrow = draw(&mut plain, Kind::Arrow, (0., 0.), (200., 0.));
    plain.pointer_down(vec2(200., 0.), Button::Left, PLAIN, 1);
    plain.pointer_move(vec2(200., 80.), PLAIN);
    plain.pointer_move(vec2(260., 120.), PLAIN);
    plain.pointer_up();
    let (points, _) = line(&plain, &arrow);
    assert!(route::orthogonal(&points), "{points:?}");
    assert_eq!(points.last(), Some(&vec2(260., 120.)), "{points:?}");
}

#[test]
fn double_clicking_a_line_writes_on_it_and_the_text_moves_with_it() {
    let mut editor = editor();
    let arrow = draw(&mut editor, Kind::Arrow, (0., 0.), (200., 0.));
    editor.pointer_down(vec2(60., 1.), Button::Left, PLAIN, 1);
    editor.pointer_up();
    editor.pointer_down(vec2(60., 1.), Button::Left, PLAIN, 2);
    editor.pointer_up();
    assert_eq!(editor.editing_kind(), Some(Kind::Arrow));
    editor.insert_text("yes");
    editor.commit_text();
    let found = editor.element(&arrow).unwrap();
    assert_eq!(found.text, "yes");
    // 字在线的中间，那里的线断开了也能点中连线
    let layout = layout::layout(found, measure);
    let area = layout::label_box(found, &layout, measure);
    assert!(area.contains(vec2(100., 0.)), "{area:?}");
    editor.selected.clear();
    click(&mut editor, (100., area.y + 1.), PLAIN);
    assert_eq!(editor.selected, vec![arrow.clone()]);
    // 拖终点：字跟着到新的中间
    editor.pointer_down(vec2(200., 0.), Button::Left, PLAIN, 1);
    editor.pointer_move(vec2(400., 0.), PLAIN);
    editor.pointer_up();
    let moved = editor.element(&arrow).unwrap();
    let area = layout::label_box(moved, &layout::layout(moved, measure), measure);
    assert!(area.contains(vec2(200., 0.)), "{area:?}");
    // 竖着的字盖住了折线中段的圆点时，圆点挪到字旁边
    let mut bent = Editor::new(measure, 9);
    let (_, _, line) = zigzag(&mut bent);
    let middle = bent.element(&line).unwrap().absolute_points()[1].lerp(bent.element(&line).unwrap().absolute_points()[2], 0.5);
    bent.element_mut(&line).unwrap().text = "yes".into();
    let found = bent.element(&line).unwrap();
    let label = layout::label_box(found, &layout::layout(found, measure), measure);
    let dot = handles_beside(found, 1., Some(label)).into_iter().find(|(handle, _)| *handle == Handle::Segment(1, false)).unwrap().1;
    assert!(label.contains(middle) && !label.contains(dot) && dot.x == middle.x, "{middle:?} {dot:?} {label:?}");
    // 再双击文字是接着改，整段选中
    editor.pointer_down(vec2(200., 0.), Button::Left, PLAIN, 1);
    editor.pointer_up();
    editor.pointer_down(vec2(200., 0.), Button::Left, PLAIN, 2);
    editor.pointer_up();
    assert_eq!(editor.selected_text().as_deref(), Some("yes"));
}

#[test]
fn straight_and_curved_lines_take_extra_bends_and_drop_them_again() {
    let mut editor = editor();
    let line = draw(&mut editor, Kind::Line, (0., 0.), (200., 0.));
    // 只点一下中间的圆点不加点
    click(&mut editor, (100., 0.), PLAIN);
    assert_eq!(editor.element(&line).unwrap().points.len(), 2);
    assert!(!editor.can_redo());
    // 拖它：在这里加一个拐点，跟着鼠标走
    drag(&mut editor, (100., 0.), (120., 80.), PLAIN);
    assert_eq!(editor.element(&line).unwrap().absolute_points(), vec![vec2(0., 0.), vec2(120., 80.), vec2(200., 0.)]);
    // 新的拐点两边又各有一个圆点，接着加
    drag(&mut editor, (60., 40.), (40., 100.), PLAIN);
    assert_eq!(editor.element(&line).unwrap().points.len(), 4);
    // 双击中间的拐点删掉
    editor.pointer_down(vec2(40., 100.), Button::Left, PLAIN, 1);
    editor.pointer_up();
    editor.pointer_down(vec2(40., 100.), Button::Left, PLAIN, 2);
    editor.pointer_up();
    assert_eq!(editor.element(&line).unwrap().absolute_points(), vec![vec2(0., 0.), vec2(120., 80.), vec2(200., 0.)]);
    editor.undo();
    assert_eq!(editor.element(&line).unwrap().points.len(), 4);

    // 曲线：圆点在曲线上，加的点也在曲线上
    let mut editor = Editor::new(measure, 3);
    editor.set_arrow(ArrowKind::Curve);
    let curve = draw(&mut editor, Kind::Arrow, (0., 0.), (200., 0.));
    let found = editor.element(&curve).unwrap().clone();
    assert_eq!(found.points.len(), 3);
    let dots: Vec<Vec2> = handles(&found, 1.).into_iter().filter(|(handle, _)| matches!(handle, Handle::Insert(_))).map(|(_, at)| at).collect();
    assert_eq!(dots.len(), 2);
    let trace: Vec<Vec2> = found.trace().into_iter().map(|point| point + vec2(found.x, found.y)).collect();
    assert!(dots.iter().all(|dot| trace.iter().any(|point| (*point - *dot).length() < 3.)), "{dots:?}");
    drag(&mut editor, (dots[0].x, dots[0].y), (dots[0].x, dots[0].y - 30.), PLAIN);
    assert_eq!(editor.element(&curve).unwrap().points.len(), 4);
    // 只剩一个控制点时双击不删
    let middle = editor.element(&curve).unwrap().absolute_points()[1];
    editor.pointer_down(middle, Button::Left, PLAIN, 1);
    editor.pointer_up();
    editor.pointer_down(middle, Button::Left, PLAIN, 2);
    editor.pointer_up();
    assert_eq!(editor.element(&curve).unwrap().points.len(), 3);
    let middle = editor.element(&curve).unwrap().absolute_points()[1];
    editor.pointer_down(middle, Button::Left, PLAIN, 1);
    editor.pointer_up();
    editor.pointer_down(middle, Button::Left, PLAIN, 2);
    editor.pointer_up();
    assert_eq!(editor.element(&curve).unwrap().points.len(), 3);
}

#[test]
fn lines_can_be_placed_point_by_point() {
    let mut editor = editor();
    editor.set_tool(Tool::Create(Kind::Line));
    click(&mut editor, (0., 0.), PLAIN);
    assert!(editor.placing_line());
    // 后面那个点跟着鼠标
    editor.pointer_move(vec2(100., 3.), PLAIN);
    let id = editor.elements.last().unwrap().id.clone();
    assert_eq!(editor.element(&id).unwrap().absolute_points(), vec![vec2(0., 0.), vec2(100., 0.)]);
    click(&mut editor, (100., 3.), PLAIN);
    editor.pointer_move(vec2(100., 100.), PLAIN);
    click(&mut editor, (100., 100.), PLAIN);
    editor.pointer_move(vec2(170., 140.), PLAIN);
    // Enter：跟着鼠标的那段不要，点下的三个点留下，选中它
    editor.finish_line();
    assert!(!editor.placing_line());
    assert_eq!(editor.element(&id).unwrap().absolute_points(), vec![vec2(0., 0.), vec2(100., 0.), vec2(100., 100.)]);
    assert_eq!((editor.selected.clone(), editor.tool), (vec![id.clone()], Tool::Select));
    editor.undo();
    assert!(editor.element(&id).is_none());

    // 双击结束：双击的地方是最后一个点
    editor.set_tool(Tool::Create(Kind::Arrow));
    click(&mut editor, (0., 200.), PLAIN);
    editor.pointer_move(vec2(150., 200.), PLAIN);
    click(&mut editor, (150., 200.), PLAIN);
    editor.pointer_move(vec2(150., 260.), PLAIN);
    editor.pointer_down(vec2(150., 260.), Button::Left, PLAIN, 1);
    editor.pointer_up();
    editor.pointer_down(vec2(150., 260.), Button::Left, PLAIN, 2);
    editor.pointer_up();
    let arrow = editor.elements.last().unwrap();
    assert_eq!(arrow.absolute_points(), vec![vec2(0., 200.), vec2(150., 200.), vec2(150., 260.)]);
    assert!(!editor.placing_line());

    // 点到形状上就连上并结束
    let shape = draw(&mut editor, Kind::Rectangle, (300., 0.), (400., 60.));
    editor.set_tool(Tool::Create(Kind::Arrow));
    click(&mut editor, (100., 400.), PLAIN);
    editor.pointer_move(vec2(200., 400.), PLAIN);
    click(&mut editor, (200., 400.), PLAIN);
    editor.pointer_move(vec2(302., 30.), PLAIN);
    click(&mut editor, (302., 30.), PLAIN);
    let bound = editor.elements.last().unwrap();
    assert!(!editor.placing_line());
    assert_eq!(bound.end_bind.as_ref().map(|bind| bind.id.as_str()), Some(shape.as_str()));
    assert_eq!(bound.points.len(), 3);

    // 只点了一下就按 Esc：什么都不留
    let count = editor.elements.len();
    editor.set_tool(Tool::Create(Kind::Line));
    click(&mut editor, (500., 500.), PLAIN);
    editor.escape();
    assert_eq!(editor.elements.len(), count);

    // 折线点两下：起点和终点，中间自己走
    elbow(&mut editor);
    editor.set_tool(Tool::Create(Kind::Arrow));
    click(&mut editor, (600., 0.), PLAIN);
    editor.pointer_move(vec2(700., 80.), PLAIN);
    click(&mut editor, (700., 80.), PLAIN);
    let routed = editor.elements.last().unwrap().absolute_points();
    assert!(!editor.placing_line());
    assert!(route::orthogonal(&routed) && routed.first() == Some(&vec2(600., 0.)) && routed.last() == Some(&vec2(700., 80.)), "{routed:?}");
}

#[test]
fn grouped_elements_are_picked_and_moved_together() {
    let mut editor = editor();
    let a = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
    let b = draw(&mut editor, Kind::Rectangle, (200., 0.), (300., 60.));
    let c = draw(&mut editor, Kind::Rectangle, (0., 200.), (100., 260.));
    editor.selected = vec![a.clone(), b.clone()];
    assert_eq!(editor.grouping(), (true, false));
    editor.group_selected();
    assert_eq!(editor.grouping(), (false, true));
    // 点中其中一个就是整组
    click(&mut editor, (700., 700.), PLAIN);
    click(&mut editor, (250., 0.), PLAIN);
    assert_eq!(editor.selected, vec![b.clone(), a.clone()]);
    // 拖动一起走
    drag(&mut editor, (250., 30.), (250., 80.), PLAIN);
    assert_eq!((editor.element(&a).unwrap().y, editor.element(&b).unwrap().y), (50., 50.));
    // 框选只框到一个也选中整组；Shift 点整组取消
    click(&mut editor, (700., 700.), PLAIN);
    drag(&mut editor, (-10., 40.), (110., 270.), PLAIN);
    assert_eq!(editor.selected.len(), 3);
    click(&mut editor, (250., 50.), SHIFT);
    assert_eq!(editor.selected, vec![c.clone()]);
    // 复制出来的是新的一组
    click(&mut editor, (0., 80.), PLAIN);
    editor.duplicate_selected();
    let copies: Vec<&Element> = editor.elements.iter().filter(|element| editor.selected.contains(&element.id)).collect();
    let original = editor.element(&a).unwrap().groups.clone();
    assert_eq!(copies.len(), 2);
    assert!(copies.iter().all(|copy| copy.groups.len() == 1 && copy.groups != original));
    // 拆开以后各选各的
    editor.selected = vec![a.clone(), b.clone()];
    editor.ungroup_selected();
    click(&mut editor, (700., 700.), PLAIN);
    click(&mut editor, (250., 50.), PLAIN);
    assert_eq!(editor.selected, vec![b.clone()]);
    // 存进文件再读回来编组还在
    editor.undo();
    // 选中框整组画一个，不在组里的单独画
    editor.selected = vec![a.clone(), b.clone(), c.clone()];
    let (loose, groups) = editor.selection_outlines();
    assert_eq!(loose.iter().map(|element| element.id.clone()).collect::<Vec<_>>(), vec![c.clone()]);
    assert_eq!(groups, vec![editor.element(&a).unwrap().aabb().union(editor.element(&b).unwrap().aabb())]);
    let loaded = file::load(&file::save(&editor.elements, measure)).unwrap().elements;
    assert_eq!(loaded.iter().find(|element| element.id == a).unwrap().groups, original);
}

#[test]
fn double_clicking_a_fixed_dot_hands_the_line_back_to_auto_routing() {
    let mut editor = editor();
    let (_, _, arrow) = zigzag(&mut editor);
    let auto = line(&editor, &arrow);
    drag(&mut editor, (250., 130.), (180., 130.), PLAIN);
    editor.pointer_down(vec2(180., 130.), Button::Left, PLAIN, 1);
    editor.pointer_up();
    editor.pointer_down(vec2(180., 130.), Button::Left, PLAIN, 2);
    editor.pointer_up();
    assert_eq!(line(&editor, &arrow), auto);
    editor.undo();
    assert_eq!(line(&editor, &arrow).1, vec![1]);
}

#[test]
fn fixed_segments_are_saved_and_survive_a_type_change_reset() {
    let mut editor = editor();
    let (_, _, arrow) = zigzag(&mut editor);
    drag(&mut editor, (250., 130.), (180., 130.), PLAIN);
    let saved = file::save(&editor.elements, measure);
    let value: serde_json::Value = serde_json::from_str(&saved).unwrap();
    let entry = value["elements"].as_array().unwrap().iter().find(|entry| entry["id"] == arrow.as_str()).unwrap();
    assert_eq!(entry["fixedSegments"], serde_json::json!([{ "index": 2, "start": [80., 0.], "end": [80., 200.] }]));
    let loaded = file::load(&saved).unwrap().elements;
    assert_eq!(loaded.iter().find(|element| element.id == arrow).unwrap().fixed, vec![1]);
    // 换成直线再换回折线：手动调的都不要了
    editor.selected = vec![arrow.clone()];
    editor.set_arrow(ArrowKind::Straight);
    editor.set_arrow(ArrowKind::Elbow);
    assert!(editor.element(&arrow).unwrap().fixed.is_empty());
}

#[test]
fn clicking_a_bound_arrow_keeps_it_attached() {
    let mut editor = editor();
    draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
    draw(&mut editor, Kind::Rectangle, (400., 0.), (500., 60.));
    let arrow = draw(&mut editor, Kind::Arrow, (102., 30.), (398., 30.));
    let undo = editor.undo.len();
    click(&mut editor, (700., 700.), PLAIN);
    click(&mut editor, (250., 30.), PLAIN);
    assert_eq!(editor.selected, vec![arrow.clone()]);
    assert!(editor.element(&arrow).unwrap().start_bind.is_some());
    assert_eq!(editor.undo.len(), undo);
    // 拖走它才断开（中间的圆点是加拐点用的，从别处拖）
    drag(&mut editor, (180., 30.), (180., 130.), PLAIN);
    assert!(editor.element(&arrow).unwrap().start_bind.is_none());
    assert_eq!(editor.element(&arrow).unwrap().absolute_points(), vec![vec2(100., 130.), vec2(400., 130.)]);
}

#[test]
fn deleting_what_was_in_the_way_straightens_the_elbow_again() {
    let mut editor = editor();
    draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
    draw(&mut editor, Kind::Rectangle, (400., 0.), (500., 60.));
    elbow(&mut editor);
    let arrow = draw(&mut editor, Kind::Arrow, (102., 30.), (398., 30.));
    let direct = vec![vec2(100., 30.), vec2(400., 30.)];
    assert_eq!(editor.element(&arrow).unwrap().absolute_points(), direct);
    let wall = draw(&mut editor, Kind::Rectangle, (220., -40.), (280., 100.));
    assert!(editor.element(&arrow).unwrap().points.len() > 2);
    editor.selected = vec![wall];
    editor.delete_selected();
    assert_eq!(editor.element(&arrow).unwrap().absolute_points(), direct);
}

#[test]
fn switching_the_line_type_reshapes_selected_lines() {
    let mut editor = editor();
    let arrow = draw(&mut editor, Kind::Arrow, (0., 0.), (200., 100.));
    assert_eq!(editor.element(&arrow).unwrap().points.len(), 2);
    editor.set_arrow(ArrowKind::Elbow);
    let points = editor.element(&arrow).unwrap().absolute_points();
    assert!(points.len() > 2 && route::orthogonal(&points), "{points:?}");
    editor.set_arrow(ArrowKind::Curve);
    let curve = editor.element(&arrow).unwrap().clone();
    assert_eq!(curve.points.len(), 3);
    assert_eq!((curve.absolute_points()[0], curve.absolute_points()[2]), (vec2(0., 0.), vec2(200., 100.)));
    // 中间的控制点也能拖，两段中间还各有一个加点的圆点
    assert_eq!(handles(&curve, 1.).len(), 5);
    let middle = curve.absolute_points()[1];
    drag(&mut editor, (middle.x, middle.y), (150., 0.), PLAIN);
    assert_eq!(editor.element(&arrow).unwrap().absolute_points()[1], vec2(150., 0.));
    // 拖端点，弯的样子跟着转
    drag(&mut editor, (200., 100.), (0., 200.), PLAIN);
    let moved = editor.element(&arrow).unwrap().absolute_points();
    assert_eq!(moved[2], vec2(0., 200.));
    assert!((moved[1] - vec2(150., 0.)).length() > 10.);
    editor.set_arrow(ArrowKind::Straight);
    assert_eq!(editor.element(&arrow).unwrap().absolute_points(), vec![vec2(0., 0.), vec2(0., 200.)]);
    editor.undo();
    assert_eq!(editor.element(&arrow).unwrap().points.len(), 3);
}

#[test]
fn pictures_land_in_the_middle_and_keep_their_shape() {
    let mut editor = editor();
    let picture = Picture {
        id: "p".into(),
        mime: "image/png".into(),
        data: std::sync::Arc::new(Vec::new()),
    };
    editor.insert_picture(picture, (2000., 1000.), vec2(1000., 800.));
    let image = editor.elements[0].clone();
    assert_eq!(image.kind, Kind::Image);
    assert_eq!((image.width, image.height), (600., 300.));
    assert_eq!(image.center(), vec2(500., 400.));
    assert_eq!(editor.selected, vec![image.id.clone()]);
    // 拖角上的手柄，比例不变
    let corner = handles(&image, 1.).into_iter().find(|(handle, _)| *handle == Handle::Resize(1, 1)).unwrap().1;
    drag(&mut editor, (corner.x, corner.y), (corner.x + 100., corner.y + 10.), PLAIN);
    let resized = &editor.elements[0];
    assert!((resized.width / resized.height - 2.).abs() < 0.01, "{} {}", resized.width, resized.height);
    assert!(resized.width > 650.);
    editor.undo();
    editor.undo();
    assert!(editor.elements.is_empty());
}

#[test]
fn each_end_takes_its_own_head() {
    let mut editor = editor();
    let arrow = draw(&mut editor, Kind::Arrow, (0., 0.), (100., 0.));
    assert_eq!((editor.shown_head(false), editor.shown_head(true)), (Some(None), Some(Some(Head::Arrow))));
    editor.set_head(false, Some(Head::Diamond));
    editor.set_head(true, Some(Head::ZeroOrMany));
    let found = editor.element(&arrow).unwrap();
    assert_eq!((found.start_head, found.end_head), (Some(Head::Diamond), Some(Head::ZeroOrMany)));
    // 以后画的箭头也是这样
    let next = draw(&mut editor, Kind::Arrow, (0., 50.), (100., 50.));
    assert_eq!(editor.element(&next).unwrap().start_head, Some(Head::Diamond));
    editor.set_head(true, None);
    assert_eq!(editor.element(&next).unwrap().end_head, None);
}

#[test]
fn frames_carry_what_is_inside_them() {
    let mut editor = editor();
    let frame = draw(&mut editor, Kind::Frame, (0., 0.), (300., 200.));
    let inside = draw(&mut editor, Kind::Rectangle, (50., 50.), (150., 120.));
    let outside = draw(&mut editor, Kind::Rectangle, (400., 50.), (500., 120.));
    assert_eq!(editor.element(&inside).unwrap().frame.as_deref(), Some(frame.as_str()));
    assert!(editor.element(&outside).unwrap().frame.is_none());
    // 画框只有边框能点中，拖它的时候里面的东西一起走
    click(&mut editor, (0., 60.), PLAIN);
    assert_eq!(editor.selected, vec![frame.clone()]);
    drag(&mut editor, (0., 60.), (20., 70.), PLAIN);
    let moved = editor.element(&inside).unwrap();
    assert_eq!((moved.x, moved.y), (70., 60.));
    assert_eq!(editor.element(&outside).unwrap().x, 400.);
    // 删掉画框，里面的也删掉
    editor.delete_selected();
    assert_eq!(editor.elements.iter().map(|element| element.id.clone()).collect::<Vec<_>>(), vec![outside]);
}

#[test]
fn sticky_notes_start_yellow_and_take_text_right_away() {
    let mut editor = editor();
    editor.set_style(|style| style.background = Some(Color(1, 2, 3)));
    editor.set_tool(Tool::Create(Kind::Sticky));
    click(&mut editor, (200., 200.), PLAIN);
    assert_eq!(editor.editing_kind(), Some(Kind::Sticky));
    editor.insert_text("待办");
    editor.commit_text();
    let note = editor.elements.last().unwrap();
    assert_eq!((note.kind, note.text.as_str()), (Kind::Sticky, "待办"));
    assert_eq!((note.width, note.height), (STICKY_SIZE, STICKY_SIZE));
    assert_eq!(note.style.background, Some(STICKY_COLOR));
    assert_eq!((note.x, note.y), (100., 100.));
}

#[test]
fn shapes_hold_text_and_grow_to_fit_it() {
    let mut editor = editor();
    let rect = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 40.));
    editor.pointer_down(vec2(50., 20.), Button::Left, PLAIN, 2);
    editor.pointer_up();
    assert_eq!(editor.editing_kind(), Some(Kind::Rectangle));
    // 每个字宽 10，一行放 8 个；24 个字要三行，每行高 25
    editor.insert_text(&"字".repeat(24));
    editor.commit_text();
    let found = editor.element(&rect).unwrap();
    assert_eq!(found.text.chars().count(), 24);
    assert_eq!(found.height, 95.);
}

#[test]
fn a_slider_drag_is_one_undo_step() {
    let mut editor = editor();
    let rect = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 40.));
    editor.begin_adjusting();
    for opacity in [80, 60, 40] {
        editor.set_style(|style| style.opacity = opacity);
    }
    editor.end_adjusting();
    assert_eq!(editor.element(&rect).unwrap().style.opacity, 40);
    editor.undo();
    assert_eq!(editor.element(&rect).unwrap().style.opacity, 100);
}

#[test]
fn inserted_groups_land_in_the_middle_and_rename_only_taken_ids() {
    let mut editor = editor();
    let mut first = Element::new(Kind::Rectangle, "a".into(), 1, Style::default(), vec2(0., 0.));
    (first.width, first.height) = (100., 50.);
    let mut second = Element::new(Kind::Arrow, "b".into(), 2, Style::default(), vec2(50., 50.));
    second.points.push(vec2(0., 50.));
    second.refresh_size();
    second.start_bind = Some(Bind { id: "a".into(), ratio: vec2(0.5, 1.) });
    let group = vec![first, second];
    assert!(editor.insert_in_view(group.clone(), vec2(800., 600.)).is_empty());
    assert_eq!(editor.elements.len(), 2);
    let rect = &editor.elements[0];
    assert_eq!(rect.id, "a");
    assert_eq!((rect.x, rect.y), (350., 250.));
    assert_eq!(editor.elements[1].start_bind.as_ref().unwrap().id, rect.id);
    assert_eq!(editor.selected.len(), 2);
    // 再放一次就重名了：换成新的 id，连线也跟着换，对应关系报出来
    let renamed = editor.insert_in_view(group, vec2(800., 600.));
    assert_eq!(renamed.iter().map(|(old, _)| old.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!((&editor.elements[2].id, &editor.elements[3].start_bind.as_ref().unwrap().id), (&renamed[0].1, &renamed[0].1));
    assert_eq!(editor.elements[1].start_bind.as_ref().unwrap().id, "a");
    editor.undo();
    editor.undo();
    assert!(editor.elements.is_empty());
}

/// 一块 100×50 的矩形，左上角在原点，用来反复导入。
fn block() -> Vec<Element> {
    let mut rect = Element::new(Kind::Rectangle, "a".into(), 1, Style::default(), vec2(0., 0.));
    (rect.width, rect.height) = (100., 50.);
    vec![rect]
}

#[test]
fn repeated_imports_go_to_empty_space_and_never_overlap() {
    let mut editor = editor();
    let viewport = vec2(800., 600.);
    for _ in 0..6 {
        editor.insert_in_view(block(), viewport);
    }
    let boxes: Vec<Rect> = editor.elements.iter().map(|element| element.bounds()).collect();
    assert_eq!(boxes.len(), 6);
    for (index, first) in boxes.iter().enumerate() {
        for second in &boxes[index + 1..] {
            // 不重叠，还留出间距
            assert!(!first.expanded(INSERT_GAP - 1.).intersects(*second), "{first:?} {second:?}");
        }
    }
    // 第一块在正中，后面的挨着放，不会跑得很远
    assert_eq!((boxes[0].x, boxes[0].y), (350., 275.));
    let all = boxes.iter().copied().reduce(Rect::union).unwrap();
    assert!(all.w < 800. && all.h < 600., "{all:?}");
}

#[test]
fn an_import_beside_another_lines_up_with_it() {
    let mut editor = editor();
    let viewport = vec2(800., 600.);
    // 先放一块占住正中，下一块放到它旁边时和它上边或左边对齐
    editor.insert_in_view(block(), viewport);
    editor.insert_in_view(block(), viewport);
    let (first, second) = (editor.elements[0].bounds(), editor.elements[1].bounds());
    assert!((first.y - second.y).abs() < 0.01 || (first.x - second.x).abs() < 0.01, "{first:?} {second:?}");
}

#[test]
fn pictures_also_go_beside_what_is_there() {
    let mut editor = editor();
    editor.insert_in_view(block(), vec2(800., 600.));
    let picture = Picture { id: "p".into(), mime: "image/png".into(), data: std::sync::Arc::new(Vec::new()) };
    editor.insert_picture(picture, (100., 50.), vec2(800., 600.));
    let (first, second) = (editor.elements[0].bounds(), editor.elements[1].bounds());
    assert!(!first.intersects(second), "{first:?} {second:?}");
}

#[test]
fn a_spot_out_of_view_brings_the_view_along() {
    let mut editor = editor();
    let viewport = vec2(800., 600.);
    // 一块大板子占满了视野，新内容只能放到外面
    let mut wall = Element::new(Kind::Rectangle, "w".into(), 1, Style::default(), vec2(-200., -200.));
    (wall.width, wall.height) = (1200., 1000.);
    editor.insert_in_view(vec![wall], viewport);
    editor.camera = Camera::default();
    editor.insert_in_view(block(), viewport);
    let placed = editor.elements[1].bounds();
    let (top_left, bottom_right) = (editor.camera.to_scene(Vec2::default()), editor.camera.to_scene(viewport));
    let seen = Rect { x: top_left.x, y: top_left.y, w: bottom_right.x - top_left.x, h: bottom_right.y - top_left.y };
    assert!(seen.contains_rect(placed), "{placed:?} not in {seen:?}");
    assert!(!placed.intersects(editor.elements[0].bounds()));
}

#[test]
fn restoring_a_board_tidies_it_without_an_undo_step() {
    let mut editor = editor();
    let mut frame = Element::new(Kind::Frame, "f".into(), 1, Style::default(), vec2(0., 0.));
    (frame.width, frame.height) = (300., 200.);
    let mut rect = Element::new(Kind::Rectangle, "r".into(), 2, Style::default(), vec2(50., 50.));
    (rect.width, rect.height) = (100., 50.);
    editor.restore(vec![frame, rect]);
    assert_eq!(editor.element("r").unwrap().frame.as_deref(), Some("f"));
    click(&mut editor, (100., 50.), PLAIN);
    assert!(!editor.can_undo());
}

#[test]
fn only_the_dragged_elements_are_active() {
    let mut editor = editor();
    let still = draw(&mut editor, Kind::Rectangle, (0., 0.), (50., 50.));
    let moving = draw(&mut editor, Kind::Rectangle, (100., 0.), (150., 50.));
    editor.pointer_down(vec2(100., 25.), Button::Left, PLAIN, 1);
    assert!(editor.active().contains(moving.as_str()) && !editor.active().contains(still.as_str()));
    editor.pointer_up();
    assert!(!editor.active().contains(moving.as_str()));
}

/// 沿着一圈点拖一遍套索。
fn lasso(editor: &mut Editor, outline: &[(f32, f32)], modifiers: Modifiers) {
    editor.set_tool(Tool::Lasso);
    editor.pointer_down(vec2(outline[0].0, outline[0].1), Button::Left, modifiers, 1);
    for point in &outline[1..] {
        editor.pointer_move(vec2(point.0, point.1), modifiers);
    }
}

#[test]
fn lasso_selects_what_it_encloses_and_then_drags_it() {
    let mut editor = editor();
    let inside = draw(&mut editor, Kind::Rectangle, (100., 100.), (160., 140.));
    let line = draw(&mut editor, Kind::Line, (120., 160.), (180., 180.));
    let outside = draw(&mut editor, Kind::Rectangle, (400., 100.), (460., 140.));
    let around = [(80., 80.), (200., 80.), (200., 200.), (80., 200.)];
    lasso(&mut editor, &around, PLAIN);
    // 还没松手就能看到圈住了什么
    assert_eq!(editor.lasso().map(<[Vec2]>::len), Some(4));
    assert_eq!(editor.selected, vec![inside.clone(), line.clone()]);
    editor.pointer_up();
    assert!(editor.lasso().is_none());
    assert_eq!((editor.tool, editor.selected.len()), (Tool::Lasso, 2));
    assert!(!editor.can_undo() || editor.elements.len() == 3);

    // 按在选中的东西上拖，是移动，不是重新圈
    let before = editor.element(&inside).unwrap().bounds();
    assert_eq!(editor.hover(vec2(130., 120.)), Hover::Element);
    drag(&mut editor, (130., 120.), (150., 150.), PLAIN);
    assert_eq!(editor.element(&inside).unwrap().bounds(), Rect { x: before.x + 20., y: before.y + 30., ..before });
    assert_eq!(editor.element(&line).unwrap().bounds().x, 140.);
    assert_eq!(editor.element(&outside).unwrap().bounds().x, 400.);
    assert_eq!(editor.selected.len(), 2);

    // 按住 Shift 再圈是加选；不按是重新选
    lasso(&mut editor, &[(380., 80.), (480., 80.), (480., 160.), (380., 160.)], PLAIN);
    editor.pointer_up();
    assert_eq!(editor.selected, vec![outside.clone()]);
    editor.pointer_down(vec2(90., 90.), Button::Left, SHIFT, 1);
    for point in [(240., 90.), (240., 240.), (90., 240.)] {
        editor.pointer_move(vec2(point.0, point.1), SHIFT);
    }
    editor.pointer_up();
    assert_eq!(editor.selected.len(), 3);
}

#[test]
fn lasso_ignores_elements_that_are_mostly_outside() {
    let mut editor = editor();
    draw(&mut editor, Kind::Rectangle, (100., 100.), (300., 200.));
    // 只圈住了左上角
    lasso(&mut editor, &[(80., 80.), (160., 80.), (160., 160.), (80., 160.)], PLAIN);
    editor.pointer_up();
    assert!(editor.selected.is_empty());
    // 两个点圈不出范围
    lasso(&mut editor, &[(0., 0.), (500., 500.)], PLAIN);
    editor.pointer_up();
    assert!(editor.selected.is_empty());
}

#[test]
fn bucket_fills_the_shape_under_the_pointer() {
    let mut editor = editor();
    let frame = draw(&mut editor, Kind::Frame, (0., 0.), (400., 300.));
    let rect = draw(&mut editor, Kind::Rectangle, (50., 50.), (150., 120.));
    let ellipse = draw(&mut editor, Kind::Ellipse, (200., 50.), (300., 150.));
    editor.set_tool(Tool::Bucket);
    let red = Color(0xff, 0xc9, 0xc9);
    editor.bucket = (Some(red), FillStyle::CrossHatch);

    // 空心的矩形点不中里面，油漆桶照样能填
    click(&mut editor, (100., 85.), PLAIN);
    let filled = editor.element(&rect).unwrap().style;
    assert_eq!((filled.background, filled.fill), (Some(red), FillStyle::CrossHatch));
    assert_eq!(editor.tool, Tool::Bucket);
    // 椭圆外接框的角上不算在椭圆里，填的是后面的画框
    click(&mut editor, (203., 53.), PLAIN);
    assert_eq!(editor.element(&ellipse).unwrap().style.background, None);
    assert_eq!(editor.element(&frame).unwrap().style.background, Some(red));
    // 点在什么都没有的地方不产生撤销记录
    let steps = editor.undo.len();
    click(&mut editor, (900., 900.), PLAIN);
    assert_eq!(editor.undo.len(), steps);

    // 选透明就是清掉背景；每次填充是一步撤销
    editor.bucket.0 = None;
    click(&mut editor, (100., 85.), PLAIN);
    assert_eq!(editor.element(&rect).unwrap().style.background, None);
    editor.undo();
    assert_eq!(editor.element(&rect).unwrap().style.background, Some(red));
}

#[test]
fn bucket_keeps_sticky_notes_solid() {
    let mut editor = editor();
    editor.set_tool(Tool::Create(Kind::Sticky));
    click(&mut editor, (300., 300.), PLAIN);
    editor.commit_text();
    editor.set_tool(Tool::Bucket);
    editor.bucket = (Some(Color(0xb2, 0xf2, 0xbb)), FillStyle::Hachure);
    click(&mut editor, (300., 300.), PLAIN);
    let note = editor.elements[0].style;
    assert_eq!((note.background, note.fill), (Some(Color(0xb2, 0xf2, 0xbb)), FillStyle::Solid));
}

#[test]
fn sticky_notes_and_comments_remember_the_day_they_were_made() {
    let mut editor = editor();
    editor.today = "2026-11-11".into();
    editor.set_tool(Tool::Create(Kind::Sticky));
    click(&mut editor, (300., 300.), PLAIN);
    editor.insert_text("备忘");
    editor.commit_text();
    assert_eq!(editor.elements[0].date, "2026-11-11");
    // 复制出来的还是原来的日期
    editor.today = "2026-12-01".into();
    editor.duplicate_selected();
    assert_eq!(editor.elements[1].date, "2026-11-11");
}

const NOW: &str = "2026-11-12 09:30";

#[test]
fn comments_sit_above_the_canvas_out_of_reach_of_its_tools() {
    let mut editor = editor();
    draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
    editor.set_tool(Tool::Create(Kind::Comment));
    // 评论工具点在画布上，编辑器自己不放东西
    click(&mut editor, (200., 100.), PLAIN);
    assert_eq!(editor.elements.len(), 1);
    assert_eq!(editor.add_comment(vec2(200., 100.), "   ", NOW), None);
    let id = editor.add_comment(vec2(200., 100.), " 这里要改 ", NOW).unwrap();
    let comment = editor.element(&id).unwrap().clone();
    assert_eq!((comment.kind, comment.tip(), comment.text.as_str(), comment.date.as_str()), (Kind::Comment, vec2(200., 100.), "这里要改", NOW));

    // 点、框选、全选、橡皮擦都碰不到它，导出的图里也没有
    editor.set_tool(Tool::Select);
    click(&mut editor, (210., 90.), PLAIN);
    assert!(editor.selected.is_empty());
    drag(&mut editor, (-50., -50.), (400., 400.), PLAIN);
    assert_eq!(editor.selected.len(), 1);
    editor.select_all();
    assert_eq!(editor.selected.len(), 1);
    editor.set_tool(Tool::Eraser);
    drag(&mut editor, (205., 95.), (215., 85.), PLAIN);
    assert_eq!(editor.comments().count(), 1);
    assert_eq!(editor.export_set().iter().map(|element| element.kind).collect::<Vec<_>>(), [Kind::Rectangle]);

    // 放下评论可以撤销
    editor.undo();
    assert_eq!(editor.comments().count(), 0);
    editor.redo();
    assert_eq!(editor.comments().count(), 1);
}

#[test]
fn comment_threads_take_replies_edits_and_get_resolved() {
    let mut editor = editor();
    let id = editor.add_comment(vec2(10., 10.), "第一条", NOW).unwrap();
    editor.reply_to_comment(&id, "", NOW);
    editor.reply_to_comment(&id, "补充一下", "2026-11-12 10:00");
    editor.reply_to_comment(&id, "再补充", "2026-11-12 10:05");
    let texts = |editor: &Editor| -> Vec<String> {
        let comment = editor.element(&id).unwrap();
        std::iter::once(comment.text.clone()).chain(comment.replies.iter().map(|reply| reply.text.clone())).collect()
    };
    assert_eq!(texts(&editor), ["第一条", "补充一下", "再补充"]);
    editor.edit_comment(&id, 0, "第一条（改）");
    editor.edit_comment(&id, 2, "再补充（改）");
    // 评论本身清空不算数，补充清空了就是删掉
    editor.edit_comment(&id, 0, "  ");
    assert_eq!(texts(&editor), ["第一条（改）", "补充一下", "再补充（改）"]);
    editor.edit_comment(&id, 1, "  ");
    editor.delete_reply(&id, 9);
    assert_eq!(texts(&editor), ["第一条（改）", "再补充（改）"]);

    editor.resolve_comment(&id, true);
    assert!(editor.element(&id).unwrap().resolved);
    // 处理完的评论又有人回复，就重新打开
    editor.reply_to_comment(&id, "还有问题", NOW);
    assert!(!editor.element(&id).unwrap().resolved);
    editor.undo();
    assert!(editor.element(&id).unwrap().resolved);

    editor.delete_comment(&id);
    assert_eq!(editor.comments().count(), 0);
}

#[test]
fn dragging_a_comment_is_one_undo_step_and_frames_leave_it_alone() {
    let mut editor = editor();
    draw(&mut editor, Kind::Frame, (0., 0.), (300., 300.));
    let id = editor.add_comment(vec2(100., 100.), "看这里", NOW).unwrap();
    assert_eq!(editor.element(&id).unwrap().frame, None);
    let steps = editor.undo.len();
    editor.drag_comment(&id, vec2(120., 110.));
    editor.drag_comment(&id, vec2(150., 140.));
    editor.drop_comment();
    assert_eq!((editor.element(&id).unwrap().tip(), editor.undo.len()), (vec2(150., 140.), steps + 1));
    editor.undo();
    assert_eq!(editor.element(&id).unwrap().tip(), vec2(100., 100.));

    // 把评论的位置挪到屏幕上指定的地方
    editor.bring_to(vec2(100., 100.), vec2(400., 300.));
    assert_eq!(editor.camera.to_screen(vec2(100., 100.)), vec2(400., 300.));
}

#[test]
fn comments_stick_to_what_they_were_put_on() {
    let mut editor = editor();
    let id = draw(&mut editor, Kind::Rectangle, (0., 0.), (100., 60.));
    let pin = editor.add_comment(vec2(75., 30.), "改一下", NOW).unwrap();
    let tip = |editor: &Editor| editor.comment_tip(editor.element(&pin).unwrap());
    assert_eq!(editor.element(&pin).unwrap().on, Some(Bind { id: id.clone(), ratio: vec2(0.75, 0.5) }));

    // 拖到一半就跟着，松手后写回自己的坐标，撤销一步一起回去
    editor.set_tool(Tool::Select);
    let steps = editor.undo.len();
    half_drag(&mut editor, (0., 15.), (50., 65.));
    assert_eq!(tip(&editor), vec2(125., 80.));
    editor.pointer_up();
    assert_eq!((editor.element(&pin).unwrap().tip(), editor.undo.len()), (vec2(125., 80.), steps + 1));
    editor.undo();
    assert_eq!(editor.element(&pin).unwrap().tip(), vec2(75., 30.));
    // 缩放按比例，旋转绕着中心
    editor.change(|editor| editor.element_mut(&id).unwrap().width = 200.);
    assert_eq!(editor.element(&pin).unwrap().tip(), vec2(150., 30.));
    editor.change(|editor| editor.element_mut(&id).unwrap().angle = std::f32::consts::FRAC_PI_2);
    assert!((editor.element(&pin).unwrap().tip() - vec2(100., 80.)).length() < 0.01);

    // 复制图形不复制评论；图形删了评论留在原处，撤销又贴回去
    editor.selected = vec![id.clone()];
    editor.duplicate_selected();
    assert_eq!(editor.comments().count(), 1);
    editor.selected = vec![id.clone()];
    editor.delete_selected();
    assert_eq!(editor.element(&pin).unwrap().on, None);
    assert!((tip(&editor) - vec2(100., 80.)).length() < 0.01);
    editor.undo();
    assert!(editor.element(&pin).unwrap().on.is_some());

    // 拖到空处就固定在那里
    editor.drag_comment(&pin, vec2(900., 900.));
    editor.drop_comment();
    assert_eq!((editor.element(&pin).unwrap().on.clone(), tip(&editor)), (None, vec2(900., 900.)));
}

#[test]
fn comments_pick_the_thing_under_the_pointer() {
    let mut editor = editor();
    let frame = draw(&mut editor, Kind::Frame, (0., 0.), (600., 600.));
    let outer = draw(&mut editor, Kind::Rectangle, (50., 50.), (400., 400.));
    let inner = draw(&mut editor, Kind::Ellipse, (100., 100.), (200., 200.));
    let line = draw(&mut editor, Kind::Draw, (300., 100.), (300., 300.));
    let host = |editor: &Editor, x: f32, y: f32| editor.comment_host(vec2(x, y)).map(|host| host.id.clone());
    assert_eq!(host(&editor, 550., 550.), Some(frame));
    assert_eq!(host(&editor, 350., 350.), Some(outer.clone()));
    assert_eq!(host(&editor, 150., 150.), Some(inner));
    assert_eq!(host(&editor, 301., 200.), Some(line));
    assert_eq!(host(&editor, 700., 100.), None);
    // 锁住的底图也能贴
    editor.element_mut(&outer).unwrap().locked = true;
    assert_eq!(host(&editor, 350., 350.), Some(outer));
}

/// 拖到一半、还没松手。
fn half_drag(editor: &mut Editor, from: (f32, f32), to: (f32, f32)) {
    editor.pointer_down(vec2(from.0, from.1), Button::Left, PLAIN, 1);
    editor.pointer_move(vec2(to.0, to.1), PLAIN);
}

fn position(editor: &Editor, id: &str) -> (f32, f32) {
    let element = editor.element(id).unwrap();
    (element.x, element.y)
}

fn solid(editor: &mut Editor) -> String {
    let id = draw(editor, Kind::Rectangle, (0., 0.), (100., 80.));
    editor.set_style(|style| style.background = Some(Color(1, 2, 3)));
    id
}

#[test]
fn undo_in_the_middle_of_a_drag_takes_back_that_drag() {
    let mut editor = editor();
    let id = solid(&mut editor);
    half_drag(&mut editor, (50., 40.), (150., 40.));
    assert_eq!(position(&editor, &id), (100., 0.));
    editor.undo();
    assert_eq!(position(&editor, &id), (0., 0.));
    // 鼠标还按着，接着动、再松手都不该再改画布，也不能把重做冲掉
    editor.pointer_move(vec2(300., 40.), PLAIN);
    editor.pointer_up();
    assert_eq!(position(&editor, &id), (0., 0.));
    assert!(editor.can_redo());
    editor.redo();
    assert_eq!(position(&editor, &id), (100., 0.));
}

#[test]
fn a_command_in_the_middle_of_a_drag_leaves_both_undoable() {
    let mut editor = editor();
    let id = solid(&mut editor);
    half_drag(&mut editor, (50., 40.), (150., 40.));
    editor.nudge(vec2(0., 5.));
    editor.pointer_move(vec2(400., 40.), PLAIN);
    editor.pointer_up();
    assert_eq!(position(&editor, &id), (100., 5.));
    editor.undo();
    assert_eq!(position(&editor, &id), (100., 0.));
    editor.undo();
    assert_eq!(position(&editor, &id), (0., 0.));
}

#[test]
fn switching_tools_in_the_middle_of_drawing_keeps_one_undo_step() {
    let mut editor = editor();
    editor.set_tool(Tool::Create(Kind::Rectangle));
    half_drag(&mut editor, (0., 0.), (100., 80.));
    editor.set_tool(Tool::Create(Kind::Ellipse));
    editor.pointer_up();
    assert_eq!(editor.tool, Tool::Create(Kind::Ellipse));
    assert_eq!(editor.elements.len(), 1);
    editor.undo();
    assert!(editor.elements.is_empty());
    assert!(!editor.can_undo());
}

#[test]
fn a_second_button_does_not_disturb_the_drag() {
    let mut editor = editor();
    editor.set_tool(Tool::Create(Kind::Rectangle));
    half_drag(&mut editor, (0., 0.), (1., 1.));
    editor.pointer_down(vec2(1., 1.), Button::Middle, PLAIN, 1);
    editor.pointer_move(vec2(100., 80.), PLAIN);
    editor.pointer_up();
    assert_eq!(editor.elements.len(), 1);
    assert_eq!(editor.elements[0].bounds(), Rect { x: 0., y: 0., w: 100., h: 80. });
}

#[test]
fn typing_an_opacity_then_dragging_are_two_steps() {
    let mut editor = editor();
    let id = solid(&mut editor);
    editor.begin_adjusting();
    editor.set_style(|style| style.opacity = 50);
    // 输入框失去焦点的通知要到下一帧才来，这时已经按下鼠标开始拖了
    half_drag(&mut editor, (50., 40.), (150., 40.));
    editor.end_adjusting();
    editor.pointer_move(vec2(250., 40.), PLAIN);
    editor.pointer_up();
    assert_eq!(position(&editor, &id), (200., 0.));
    editor.undo();
    assert_eq!((position(&editor, &id), editor.element(&id).unwrap().style.opacity), ((0., 0.), 50));
    editor.undo();
    assert_eq!(editor.element(&id).unwrap().style.opacity, 100);
}

const CTRL: Modifiers = Modifiers { shift: false, ctrl: true };

/// 三个实心矩形，分别在 0、200、500，高低不一。
fn three(editor: &mut Editor) -> Vec<String> {
    let spots = [((0., 0.), (100., 80.)), ((200., 33.), (300., 93.)), ((500., 57.), (560., 217.))];
    editor.style.background = Some(Color::WHITE);
    spots.into_iter().map(|(from, to)| {
        editor.set_tool(Tool::Create(Kind::Rectangle));
        drag(editor, from, to, PLAIN);
        editor.elements.last().unwrap().id.clone()
    }).collect()
}

#[test]
fn dragging_with_ctrl_snaps_to_neighbours_without_drifting() {
    let mut editor = editor();
    let ids = three(&mut editor);
    // 平时拖动不吸附，也没有参考线
    half_drag(&mut editor, (250., 60.), (250., 30.));
    assert_eq!((position(&editor, &ids[1]), editor.snap.is_none()), ((200., 3.), true));
    // 按住 Ctrl：上边离第一个的上边 3，吸过去，出一条参考线
    editor.pointer_move(vec2(250., 30.), CTRL);
    assert_eq!(position(&editor, &ids[1]), (200., 0.));
    assert_eq!(editor.snap.as_ref().unwrap().guides, vec![(vec2(0., 0.), vec2(300., 0.))]);
    // 一像素一像素地挪开：离开吸附范围后回到鼠标带到的位置，不会差出来
    for step in 0..=40 {
        editor.pointer_move(vec2(250., 30. - step as f32), CTRL);
    }
    assert_eq!(position(&editor, &ids[1]), (200., -37.));
    assert!(editor.snap.is_none());
    // 松开 Ctrl 就回到鼠标带到的位置
    editor.pointer_move(vec2(250., 30.), PLAIN);
    assert_eq!(position(&editor, &ids[1]), (200., 3.));
    editor.pointer_up();
    // 只是点一下，手抖了一点，不会被吸走
    half_drag(&mut editor, (250., 40.), (251., 40.));
    editor.pointer_up();
    assert_eq!(position(&editor, &ids[1]), (201., 3.));
}

#[test]
fn drawing_and_resizing_snap_the_moving_corner() {
    let mut editor = editor();
    let ids = three(&mut editor);
    editor.set_tool(Tool::Create(Kind::Rectangle));
    drag(&mut editor, (203., 150.), (297., 214.), CTRL);
    let drawn = editor.elements.last().unwrap();
    assert_eq!(drawn.bounds(), Rect { x: 200., y: 150., w: 100., h: 67. });
    let id = drawn.id.clone();
    let corner = drawn.bounds().corners()[2] + vec2(8., 8.);
    drag(&mut editor, (corner.x, corner.y), (corner.x + 203., corner.y + 40.), CTRL);
    let resized = editor.element(&id).unwrap().bounds();
    assert_eq!((resized.right(), resized.bottom()), (editor.element(&ids[2]).unwrap().x, 257.));
}

#[test]
fn arranging_moves_blocks_and_leaves_locked_ones() {
    let mut editor = editor();
    let ids = three(&mut editor);
    editor.select_all();
    assert_eq!(editor.block_count(), 3);
    editor.arrange(Arrange::Top);
    assert!(editor.elements.iter().all(|element| element.y == 0.));
    editor.arrange(Arrange::SpreadX);
    // 总宽 560，三个占 260，中间两条缝各 150
    assert_eq!(position(&editor, &ids[1]).0, 250.);
    editor.undo();
    editor.selected = ids[..2].to_vec();
    editor.group_selected();
    editor.select_all();
    assert_eq!(editor.block_count(), 2);
    editor.arrange(Arrange::Right);
    assert_eq!((position(&editor, &ids[0]).0, position(&editor, &ids[1]).0), (260., 460.));
}

#[test]
fn lines_follow_the_shapes_being_arranged() {
    for with_line in [false, true] {
        let mut editor = editor();
        let ids = three(&mut editor);
        let line = draw(&mut editor, Kind::Arrow, (400., 300.), (420., 320.));
        let bind = |id: &String, x: f32| Some(Bind { id: id.clone(), ratio: vec2(x, 0.5) });
        let arrow = editor.element_mut(&line).unwrap();
        (arrow.start_bind, arrow.end_bind) = (bind(&ids[0], 1.), bind(&ids[1], 0.));
        editor.selected = ids[..2].to_vec();
        if with_line {
            editor.selected.push(line.clone());
        }
        // 连着的线不单独算一块，对齐以后两头还在形状边上，也没有断开
        assert_eq!(editor.block_count(), 2);
        editor.arrange(Arrange::Bottom);
        let arrow = editor.element(&line).unwrap();
        assert!(arrow.start_bind.is_some() && arrow.end_bind.is_some());
        let points = arrow.absolute_points();
        for (id, point) in [(&ids[0], points[0]), (&ids[1], points[points.len() - 1])] {
            let shape = editor.element(id).unwrap();
            assert_eq!(shape.bounds().bottom(), 93.);
            assert!((shape.nearest_on_outline(point) - point).length() < 12., "{id}: {point:?}");
        }
    }
}

#[test]
fn arranging_does_not_move_what_is_locked() {
    let mut editor = editor();
    let ids = three(&mut editor);
    editor.selected = vec![ids[2].clone()];
    editor.toggle_lock();
    editor.selected = ids.clone();
    assert_eq!(editor.block_count(), 2);
    editor.arrange(Arrange::Top);
    assert_eq!((position(&editor, &ids[1]).1, position(&editor, &ids[2]).1), (0., 57.));
}

#[test]
fn locked_elements_ignore_everything_but_unlocking() {
    let mut editor = editor();
    let id = solid(&mut editor);
    editor.selected = vec![id.clone()];
    editor.toggle_lock();
    let before = editor.elements.clone();
    let area = editor.elements[0].bounds();
    let middle = (area.center().x, area.center().y);
    drag(&mut editor, middle, (middle.0 + 60., middle.1), PLAIN);
    assert!(editor.selected.is_empty());
    editor.select_all();
    assert!(editor.selected.is_empty());
    editor.set_tool(Tool::Eraser);
    drag(&mut editor, middle, (middle.0 + 5., middle.1), PLAIN);
    editor.set_tool(Tool::Bucket);
    click(&mut editor, middle, PLAIN);
    editor.set_tool(Tool::Select);
    // 点一下能选中，选中以后也改不了、删不掉
    click(&mut editor, middle, PLAIN);
    assert_eq!(editor.selected, vec![id.clone()]);
    assert!(editor.selection_locked() && editor.subjects().is_empty());
    assert_eq!(editor.hover(vec2(middle.0, middle.1)), Hover::Nothing);
    editor.nudge(vec2(5., 0.));
    editor.set_style(|style| style.opacity = 10);
    editor.delete_selected();
    drag(&mut editor, middle, (middle.0 + 60., middle.1), PLAIN);
    assert_eq!(editor.elements, before);
    editor.selected = vec![id.clone()];
    editor.duplicate_selected();
    assert!(!editor.elements[1].locked);
    editor.undo();
    editor.selected = vec![id];
    editor.toggle_lock();
    editor.delete_selected();
    assert!(editor.elements.is_empty());
}

#[test]
fn keeping_the_tool_draws_one_after_another() {
    let mut editor = editor();
    editor.keep_tool = true;
    editor.set_tool(Tool::Create(Kind::Ellipse));
    drag(&mut editor, (0., 0.), (60., 60.), PLAIN);
    drag(&mut editor, (100., 0.), (160., 60.), PLAIN);
    assert_eq!((editor.elements.len(), editor.tool), (2, Tool::Create(Kind::Ellipse)));
    assert!(editor.selected.is_empty());
    // 写完点别处只是写完，再点才写下一个
    editor.set_tool(Tool::Create(Kind::Text));
    click(&mut editor, (300., 300.), PLAIN);
    editor.insert_text("one");
    click(&mut editor, (300., 400.), PLAIN);
    assert!(editor.editing.is_none());
    assert_eq!(editor.elements.len(), 3);
    click(&mut editor, (300., 400.), PLAIN);
    assert!(editor.editing.is_some());
    editor.escape();
    editor.escape();
    assert_eq!(editor.tool, Tool::Select);
}

#[test]
fn changing_the_shape_keeps_its_lines_on_the_outline() {
    let mut editor = editor();
    let id = solid(&mut editor);
    let line = draw(&mut editor, Kind::Line, (400., 300.), (420., 320.));
    editor.element_mut(&line).unwrap().end_bind = Some(Bind { id: id.clone(), ratio: vec2(0.95, 1.) });
    editor.selected = vec![id.clone()];
    editor.set_shape((Kind::Diamond, None));
    let (shape, line) = (editor.element(&id).unwrap(), editor.element(&line).unwrap());
    assert_eq!(shape.kind, Kind::Diamond);
    let end = *line.absolute_points().last().unwrap();
    assert!((shape.nearest_on_outline(end) - end).length() < 0.1, "{end:?}");
}

#[test]
fn pasting_a_style_only_touches_what_both_have() {
    let mut editor = editor();
    let id = solid(&mut editor);
    editor.selected = vec![id];
    editor.set_style(|style| (style.stroke, style.stroke_width, style.font_size) = (Color::WHITE, 4., 36.));
    editor.copy_style();
    let line = draw(&mut editor, Kind::Arrow, (400., 300.), (500., 320.));
    editor.set_style(|style| (style.stroke, style.stroke_width, style.font_size, style.background) = (Color::BLACK, 1., 20., None));
    editor.paste_style();
    let element = editor.element(&line).unwrap();
    assert_eq!((element.style.stroke, element.style.stroke_width), (Color::WHITE, 4.));
    assert_eq!((element.style.font_size, element.style.background, element.end_head), (20., None, Some(Head::Arrow)));
}

#[test]
fn clicking_back_on_the_first_point_closes_the_line() {
    let mut editor = editor();
    editor.set_tool(Tool::Create(Kind::Line));
    for at in [(0., 0.), (100., 10.), (60., 90.), (3., 2.)] {
        editor.pointer_move(vec2(at.0, at.1), PLAIN);
        click(&mut editor, at, PLAIN);
    }
    assert!(!editor.placing_line());
    let line = &editor.elements[0];
    assert!(line.is_loop() && line.points.len() == 4 && line.points[3] == Vec2::default());
    editor.set_tool(Tool::Bucket);
    click(&mut editor, (50., 35.), PLAIN);
    assert!(editor.elements[0].style.background.is_some());
}

#[test]
fn right_aligned_text_grows_to_the_left() {
    let mut editor = editor();
    editor.set_tool(Tool::Create(Kind::Text));
    click(&mut editor, (100., 100.), PLAIN);
    editor.insert_text("ab");
    editor.commit_text();
    let right = editor.elements[0].bounds().right();
    editor.set_align(Align::End);
    let id = editor.elements[0].id.clone();
    editor.edit_text(&id);
    editor.insert_text("abcdef");
    assert_eq!(editor.elements[0].bounds().right(), right);
}

#[test]
fn formulas_are_inserted_edited_and_recolored_one_undo_step_each() {
    use crate::whiteboard::render::formula;
    let mut editor = Editor::new(measure, 1);
    let viewport = vec2(800., 600.);
    assert!(editor.insert_formula("\\frac{1}{", viewport).is_err());
    assert!(editor.elements.is_empty() && !editor.can_undo());
    editor.insert_formula("$x^2$", viewport).unwrap();
    let id = editor.selected[0].clone();
    assert_eq!(editor.selected_formula().and_then(formula::source), Some("x^2"));
    let before = editor.elements.clone();
    // 双击的位置对应到这条公式
    let center = editor.camera.to_screen(editor.elements[0].center());
    assert_eq!(editor.formula_at(center).map(|formula| formula.id.clone()), Some(id.clone()));
    editor.set_formula(&id, "\\frac{a}{b}").unwrap();
    assert_eq!(formula::source(&editor.elements[0]), Some("\\frac{a}{b}"));
    let picture = editor.elements[0].picture.clone();
    editor.set_style(|style| style.stroke = Color(0xe0, 0x31, 0x31));
    assert_ne!(editor.elements[0].picture, picture);
    editor.set_style(|style| style.font_size = 36.);
    assert!((formula::font_size(&editor.elements[0]).unwrap() - 36.).abs() < 0.01);
    assert_eq!(editor.shown_style().font_size, formula::font_size(&editor.elements[0]).unwrap());
    for _ in 0..3 {
        editor.undo();
    }
    assert_eq!(editor.elements, before);
}

#[test]
fn a_longer_formula_makes_its_shape_grow_around_the_same_center() {
    use crate::whiteboard::core::model::tests::element;
    use crate::whiteboard::render::formula;
    let mut shape = element(Kind::Rectangle, 100., 100., 80., 50.);
    (shape.id, shape.groups) = ("box".into(), vec!["g".into()]);
    let mut inner = formula::element("f".into(), 1, "x", Style::default()).unwrap();
    inner.groups = shape.groups.clone();
    (inner.x, inner.y) = (140. - inner.width / 2., 125. - inner.height / 2.);
    let mut editor = Editor::new(measure, 1);
    editor.restore(vec![shape, inner]);
    // 双击形状的空白处也是改里面的公式
    let corner = editor.camera.to_screen(vec2(110., 110.));
    assert_eq!(editor.formula_at(corner).map(|formula| formula.id.as_str()), Some("f"));
    editor.set_formula("f", "\\sum_{i=1}^{N} x_i y_i z_i w_i").unwrap();
    let (shape, inner) = (editor.element("box").unwrap(), editor.element("f").unwrap());
    assert!(shape.width > 80. && shape.bounds().contains_rect(inner.bounds()));
    assert!((shape.center() - vec2(140., 125.)).length() < 0.01 && (inner.center() - vec2(140., 125.)).length() < 0.01);
}

#[test]
fn a_print_width_on_a_frame_drives_the_font_size_inside_it() {
    use crate::whiteboard::core::model::tests::element;
    let mut frame = element(Kind::Frame, 0., 0., 890., 445.);
    frame.id = "page".into();
    let mut node = element(Kind::Rectangle, 100., 100., 200., 80.);
    (node.id, node.text, node.style.font_size) = ("node".into(), "编码器".into(), 10.);
    let mut editor = Editor::new(measure, 1);
    editor.restore(vec![frame, node]);
    editor.selected = vec!["page".into()];
    editor.set_print_width(Some(89.));
    let printed = editor.printed().unwrap();
    assert_eq!((printed.width, printed.height.map(f32::round)), (Some(Some(89.)), Some(45.)));
    assert!((printed.smallest.unwrap() - 2.83).abs() < 0.01);
    // 导出画框时带上里面的东西
    assert_eq!(editor.export_set().len(), 2);
    editor.selected = vec!["node".into()];
    assert!((editor.printed_points().unwrap().unwrap() - 2.83).abs() < 0.01 && editor.printed().is_none());
    editor.set_printed_points(7.);
    assert!((editor.printed_points().unwrap().unwrap() - 7.).abs() < 0.01);
    // 各是一步撤销
    editor.undo();
    editor.undo();
    editor.selected = vec!["page".into()];
    assert_eq!(editor.printed().unwrap().width, Some(None));
}
