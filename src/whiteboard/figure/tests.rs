use super::*;
use crate::whiteboard::core::model::tests::element;
use crate::whiteboard::core::model::{Color, Font, Form, vec2};

const ARCH: &str = "flowchart LR\n I[\"输入图像<br/>H×W×3\"]:::input --> P[\"Patch Embedding\"]:::process\n P --> A1\n subgraph enc[\"编码器 ×N\"]\n  A1[\"多头自注意力\"]:::emphasis --> N1[\"Add & Norm\"]\n  N1 --> F[\"前馈网络\"]\n  F --> N2[\"Add & Norm\"]\n  N1 -.->|残差| N2\n end\n P -.->|残差| N1\n N2 --> H[\"分类头\"]\n H --> L[\"交叉熵损失\"]:::output\n";

const EXPERIMENT: &str = "flowchart TD\n D[\"公开数据集<br/>n = 12 000\"]:::input --> S{\"划分\"}\n S -->|80%| T[训练集]\n S -->|10%| V[验证集]\n S -->|10%| E[测试集]\n T --> M[\"训练模型<br/>5 个随机种子\"]:::emphasis\n V --> M\n M --> C[\"选出最佳权重\"]\n C --> R[\"评估：准确率、F1\"]:::output\n E --> R\n";

fn recipe(mermaid: &str) -> Recipe {
    Recipe { source: Source::Mermaid(mermaid.into()), palette: Palette::Soft, look: Look::Paper }
}

fn refs(elements: &[Element]) -> Vec<&Element> {
    elements.iter().collect()
}

fn node<'a>(elements: &'a [Element], text: &str) -> &'a Element {
    elements.iter().find(|element| element.text.starts_with(text)).unwrap()
}

#[test]
fn figures_use_the_paper_look_and_role_colors() {
    let elements = compile(&recipe(ARCH)).unwrap();
    assert!(Look::Paper.is_on(&elements));
    let roles = Palette::Soft.roles();
    for (text, role) in [("输入图像", 0), ("Patch", 1), ("多头", 2), ("交叉熵", 3)] {
        let element = node(&elements, text);
        assert_eq!(element.style.background, Color::parse(roles[role].1), "{text}");
        assert_eq!(element.style.stroke, Color::parse(roles[role].2).unwrap(), "{text}");
        assert_eq!(element.text_color, Some(Color::BLACK), "{text}");
    }
    assert!(elements.iter().filter(|element| element.kind == Kind::Arrow).all(|arrow| arrow.end_head == Some(Head::Triangle)));
    let hand = compile(&Recipe { look: Look::Hand, ..recipe(ARCH) }).unwrap();
    assert!(Look::Hand.is_on(&hand) && !Look::Paper.is_on(&hand));
}

#[test]
fn own_class_definitions_win_over_the_palette() {
    let elements = compile(&recipe("flowchart LR\n classDef input fill:#ff0000\n A[x]:::input --> B[y]:::output")).unwrap();
    assert_eq!(node(&elements, "x").style.background, Some(Color(0xff, 0, 0)));
    assert_eq!(node(&elements, "y").style.background, Color::parse(Palette::Soft.roles()[3].1));
}

#[test]
fn bad_or_uneditable_diagrams_are_refused() {
    assert!(compile(&recipe("flowchart LR\n A[[[")).is_err() || compile(&recipe("not a diagram")).is_err());
    assert!(compile(&recipe("not a diagram")).is_err());
    assert!(compile(&recipe("")).is_err());
    let err = compile(&recipe("pie title x\n \"a\" : 1\n \"b\" : 2")).unwrap_err();
    assert!(err.contains("`pie`"), "{err}");
}

#[test]
fn a_drawn_figure_is_replaceable_until_the_user_edits_it() {
    for source in [ARCH, EXPERIMENT] {
        let recipe = recipe(source);
        let json = scene(&recipe, &compile(&recipe).unwrap(), None);
        let board = Board::read(&json).unwrap();
        assert_eq!(board.recipe.as_ref(), Some(&recipe));
        assert!(!board.edited && board.replaceable());
        // 打开画布、不改就再存一次：逐字节一样，仍算没动过
        let mut editor = Editor::new(render::measure, 9);
        editor.restore(board.elements.clone());
        assert_eq!(file::save_compact_with_extras(&editor.elements, &board.extras, render::measure), json);

        let edits: [fn(&mut Element); 4] = [
            |e| e.x += 12.,
            |e| e.text = "改过的字".into(),
            |e| e.style.background = Some(Color(1, 2, 3)),
            |e| e.style.roughness = 2,
        ];
        for edit in edits {
            let mut elements = board.elements.clone();
            edit(elements.iter_mut().find(|element| element.kind == Kind::Rectangle).unwrap());
            let saved = file::save_compact_with_extras(&elements, &board.extras, render::measure);
            let changed = Board::read(&saved).unwrap();
            assert!(changed.edited && !changed.replaceable());
        }
        let mut fewer = board.elements.clone();
        fewer.pop();
        assert!(Board::read(&file::save_compact_with_extras(&fewer, &board.extras, render::measure)).unwrap().edited);
    }
}

#[test]
fn boards_drawn_by_hand_are_never_replaceable() {
    let board = Board::read(&file::save_compact(&[element(Kind::Rectangle, 0., 0., 10., 10.)], render::measure)).unwrap();
    assert!(board.recipe.is_none() && !board.replaceable());
    assert!(Board::read(&file::save_compact(&[], render::measure)).unwrap().replaceable());
    assert!(Board::read("").unwrap().replaceable());
    assert!(Board::read("{oops").is_none());
}

#[test]
fn comments_do_not_count_as_edits_and_move_to_the_new_figure() {
    let recipe = recipe(EXPERIMENT);
    let first = compile(&recipe).unwrap();
    let board = Board::read(&scene(&recipe, &first, None)).unwrap();
    let mut elements = board.elements.clone();
    let on = |id: &str| Some(crate::whiteboard::core::model::Bind { id: id.into(), ratio: vec2(1., 0.) });
    for (id, target) in [("c1", node(&first, "训练模型").id.clone()), ("c2", node(&first, "选出").id.clone())] {
        let mut comment = element(Kind::Comment, 5., 5., 28., 28.);
        comment.id = id.into();
        comment.text = "这里换个说法".into();
        comment.on = on(&target);
        elements.push(comment);
    }
    let commented = Board::read(&file::save_compact_with_extras(&elements, &board.extras, render::measure)).unwrap();
    assert!(!commented.edited && commented.replaceable());

    let next = Recipe { source: Source::Mermaid(EXPERIMENT.replace("M --> C[\"选出最佳权重\"]\n C --> R", "M --> R")), ..recipe };
    let redrawn = Board::read(&scene(&next, &compile(&next).unwrap(), Some(&commented))).unwrap();
    let comments: Vec<_> = redrawn.comments().collect();
    assert_eq!(comments.len(), 2);
    assert!(comments[0].on.is_some() && comments[1].on.is_none());
    assert!(!redrawn.edited);
}

#[test]
fn checks_report_overlap_overflow_and_crossing_lines() {
    let clean = compile(&recipe(EXPERIMENT)).unwrap();
    assert_eq!(check::issues(&refs(&clean)), Vec::<String>::new());

    let boxed = |id: &str, x: f32, text: &str| {
        let mut e = element(Kind::Rectangle, x, 0., 100., 60.);
        (e.id, e.text) = (id.into(), text.into());
        e.style.font_size = 16.;
        e
    };
    let (a, b, c) = (boxed("a", 0., "A"), boxed("b", 200., "B"), boxed("c", 400., "C"));
    let mut line = element(Kind::Arrow, 100., 30., 300., 0.);
    line.start_bind = Some(crate::whiteboard::core::model::Bind { id: "a".into(), ratio: vec2(1., 0.5) });
    line.end_bind = Some(crate::whiteboard::core::model::Bind { id: "c".into(), ratio: vec2(0., 0.5) });
    let found = check::issues(&[&a, &b, &c, &line]);
    assert_eq!(found, ["The line \"A\" → \"C\" passes through \"B\"."]);

    let near = boxed("d", 260., "D");
    assert_eq!(check::issues(&[&b, &near]), ["\"B\" and \"D\" overlap."]);
    // 垫在下面的底板不算重叠
    let mut panel = element(Kind::Rectangle, -20., -20., 600., 120.);
    panel.id = "panel".into();
    assert_eq!(check::issues(&[&panel, &a, &b]), Vec::<String>::new());

    let long = boxed("e", 0., &"很长的说明文字".repeat(12));
    assert!(check::issues(&[&long])[0].contains("does not fit"));
    let formula = boxed("f", 0., "$$x$$");
    assert!(check::issues(&[&formula])[0].contains("LaTeX"));
}

#[test]
fn wide_figures_are_too_small_for_one_column() {
    let elements = compile(&recipe(ARCH)).unwrap();
    let single = check::print(&refs(&elements), check::SINGLE_COLUMN).unwrap().smallest_text_pt.unwrap();
    let double = check::print(&refs(&elements), check::DOUBLE_COLUMN).unwrap().smallest_text_pt.unwrap();
    assert!((1.5..3.5).contains(&single), "{single}");
    assert!((double / single - check::DOUBLE_COLUMN / check::SINGLE_COLUMN).abs() < 0.01);
    let found = check::print_issues(&refs(&elements), check::SINGLE_COLUMN);
    assert!(found[0].contains("flowchart TD") && found[0].contains("183 mm"), "{found:?}");

    // 竖着排就放得下；小图不会被放大到撑满一栏
    let tall = compile(&recipe(&ARCH.replace("LR", "TD"))).unwrap();
    assert_eq!(check::print_issues(&refs(&tall), check::SINGLE_COLUMN), Vec::<String>::new());
    let print = check::print(&refs(&tall), check::SINGLE_COLUMN).unwrap();
    assert!(print.height_mm <= 240. && print.width_mm < 89. && print.smallest_text_pt.unwrap() <= 8.01, "{print:?}");
}

#[test]
fn the_outline_lists_nodes_and_connections_without_image_data() {
    let mut elements = compile(&recipe(ARCH)).unwrap();
    let mut picture = element(Kind::Image, 0., -200., 40., 40.);
    picture.picture = crate::whiteboard::render::picture::from_data_url("f", "data:image/svg+xml;base64,PHN2Zy8+");
    elements.push(picture);
    let outline = Value::Object(describe::outline(&elements));
    let nodes = outline["nodes"].as_array().unwrap();
    let id_of = |text: &str| nodes.iter().find(|node| node["text"].as_str().is_some_and(|t| t.starts_with(text))).unwrap()["id"].clone();
    let links = outline["connections"].as_array().unwrap();
    assert_eq!(links.len(), 9);
    assert!(links.iter().any(|link| link["from"] == id_of("输入") && link["to"] == id_of("Patch")));
    assert!(links.iter().all(|link| !link["from"].is_null() && !link["to"].is_null()));
    assert_eq!(links.iter().filter(|link| link["label"] == "残差" && link["dashed"] == true).count(), 2);
    assert!(nodes.iter().any(|node| node["kind"] == "group") && nodes.iter().any(|node| node["kind"] == "image"));
    assert!(!outline.to_string().contains("PHN2Zy8"));
}

#[test]
fn previews_fit_the_size_limit() {
    let elements = compile(&recipe(ARCH)).unwrap();
    let png = preview_png(&refs(&elements)).unwrap();
    let image = image::load_from_memory(&png).unwrap();
    assert!(image.width().max(image.height()) <= PREVIEW_EDGE as u32 + 1 && png.len() < PREVIEW_BYTES);
    assert!(preview_png(&[]).is_none());
}

#[test]
fn switching_the_look_is_one_undo_step() {
    let mut editor = Editor::new(render::measure, 3);
    let mut locked = element(Kind::Rectangle, 900., 0., 50., 50.);
    locked.locked = true;
    let drawn = compile(&recipe(ARCH)).unwrap();
    editor.restore([drawn.clone(), vec![locked]].concat());
    assert!(!editor.look_is(Look::Hand) && editor.look_is(Look::Paper));
    editor.set_look(Look::Hand);
    assert!(editor.look_is(Look::Hand));
    assert_eq!(editor.style.font, Font::Hand);
    assert!(editor.elements.iter().filter(|element| Look::applies(element)).all(|element| element.style.roughness == 1));
    // 颜色和连线都还在
    assert_eq!(editor.elements[0].style.background, drawn[0].style.background);
    editor.undo();
    assert!(editor.look_is(Look::Paper));
}

#[test]
fn switching_the_whole_look_is_not_an_edit() {
    for source in [ARCH, EXPERIMENT] {
        for (from, to) in [(Look::Paper, Look::Hand), (Look::Hand, Look::Paper)] {
            let recipe = Recipe { look: from, ..recipe(source) };
            let opened = Board::read(&scene(&recipe, &compile(&recipe).unwrap(), None)).unwrap();
            // 打开画布、动手、存盘再读回来
            let after = |act: &dyn Fn(&mut Editor)| {
                let untouched = Untouched::of(&opened.elements, &opened.extras).unwrap();
                let mut editor = Editor::new(render::measure, 7);
                editor.restore(opened.elements.clone());
                act(&mut editor);
                let mut extras = opened.extras.clone();
                untouched.keep_stamp(&editor.elements, &mut extras);
                Board::read(&file::save_compact_with_extras(&editor.elements, &extras, render::measure)).unwrap()
            };
            let look = |board: &Board| board.recipe.as_ref().unwrap().look;
            let switched = after(&|editor| editor.set_look(to));
            assert!(switched.replaceable() && look(&switched) == to);
            // 关掉再打开，又切回来
            let again = Untouched::of(&switched.elements, &switched.extras).unwrap();
            let mut editor = Editor::new(render::measure, 8);
            editor.restore(switched.elements.clone());
            editor.set_look(from);
            let mut extras = switched.extras.clone();
            again.keep_stamp(&editor.elements, &mut extras);
            let back = Board::read(&file::save_compact_with_extras(&editor.elements, &extras, render::measure)).unwrap();
            assert!(back.replaceable() && look(&back) == from);

            let back = after(&|editor| {
                editor.set_look(to);
                editor.set_look(from);
            });
            assert!(back.replaceable() && look(&back) == from);
            let undone = after(&|editor| {
                editor.set_look(to);
                editor.undo();
            });
            assert!(undone.replaceable() && look(&undone) == from);

            // 切换之外还动了别的，或者只切换了一个元素：算改过
            let moved = after(&|editor| {
                editor.set_look(to);
                editor.elements[0].x += 20.;
            });
            assert!(moved.edited);
            let partly = after(&|editor| {
                let id = node(&editor.elements, if source == ARCH { "Patch" } else { "训练集" }).id.clone();
                editor.selected.push(id);
                editor.set_look(to);
            });
            assert!(partly.edited);
            assert!(Untouched::of(&partly.elements, &partly.extras).is_none());
        }
    }
}

// ---- 科研图描述 ----

fn figure(spec: serde_json::Value) -> Recipe {
    Recipe { source: Source::Figure(spec), palette: Palette::Soft, look: Look::Paper }
}

fn pathway() -> serde_json::Value {
    json!({ "title": "图 2", "width_mm": 183, "panels": [
        { "id": "a", "title": "通路",
          "regions": [
            { "id": "cytoplasm", "label": "细胞质", "kind": "cell", "from": [0, 1.1], "to": [3, 6.4] },
            { "id": "membrane", "label": "细胞膜", "kind": "membrane", "from": [-0.2, 0.85], "to": [3.2, 1.25] },
            { "id": "nucleus", "label": "细胞核", "kind": "nucleus", "from": [0.3, 4.3], "to": [2.7, 6.2] } ],
          "nodes": [
            { "id": "EGFR", "label": "EGFR", "at": [0, 0.55], "shape": "round", "role": "emphasis" },
            { "id": "RAS", "label": "RAS", "at": [0, 2], "shape": "ellipse" },
            { "id": "MEK", "label": "MEK", "at": [2, 2], "shape": "ellipse" },
            { "id": "drug", "label": "曲美替尼", "at": [3.3, 2], "shape": "hexagon" },
            { "id": "TF", "label": "c-Fos", "at": [1, 5] } ],
          "edges": [
            { "from": "EGFR", "to": "RAS" }, { "from": "RAS", "to": "MEK", "label": "磷酸化" },
            { "from": "drug", "to": "MEK", "kind": "inhibit" }, { "from": "MEK", "to": "TF", "label": "入核", "dashed": true } ] },
        { "id": "b",
          "nodes": [
            { "id": "hill", "tex": "\\frac{[D]^n}{EC_{50}^n + [D]^n}", "at": [0, 0] },
            { "id": "loss", "tex": "\\frac{a}{b}", "shape": "box", "at": [0, 1] },
            { "id": "db", "label": "数据库", "at": [1, 1], "shape": "cylinder" } ],
          "edges": [{ "from": "db", "to": "loss" }, { "from": "loss", "to": "db" }] } ] })
}

#[test]
fn a_pathway_is_drawn_with_regions_formulas_and_inhibition() {
    let recipe = figure(pathway());
    let elements = compile(&recipe).unwrap();
    let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap_or_else(|| panic!("no {id}"));
    assert_eq!(check::issues(&refs(&elements)), Vec::<String>::new());
    assert_eq!((find("membrane").form(), find("nucleus").kind), (Some(Form::Membrane), Kind::Ellipse));
    assert!(find("cytoplasm").bounds().contains_rect(find("MEK").bounds()) && !find("cytoplasm").bounds().intersects(find("drug").bounds()));
    let inhibit = find("drug->MEK");
    assert_eq!((inhibit.end_head, inhibit.start_head), (Some(Head::Bar), None));
    assert_eq!(inhibit.end_bind.as_ref().map(|bind| bind.id.as_str()), Some("MEK"));
    // 线穿过细胞膜，不绕开
    assert_eq!(find("EGFR->RAS").points.len(), 2);
    // 来回两条线不重叠
    assert!((find("db->loss").absolute_points()[0] - *find("loss->db").absolute_points().last().unwrap()).length() > 8.);
    // 单独的公式没有框，带形状的编成一组
    assert!(crate::whiteboard::render::formula::source(find("hill")).is_some() && find("loss-formula").groups == find("loss").groups);
    assert_eq!((find("panel-a-letter").text.as_str(), find("panel-a-title").text.as_str()), ("a", "通路"));
    // 画框正好 183 毫米，字号按它算
    let print = check::print(&refs(&elements), 89.).unwrap();
    assert!((print.width_mm - 183.).abs() < 0.1 && print.smallest_text_pt.unwrap() > 5.);

    let board = Board::read(&scene(&recipe, &elements, None)).unwrap();
    assert_eq!(board.recipe.as_ref(), Some(&recipe));
    assert!(!board.edited && board.replaceable());
    let list = serde_json::Value::Object(describe::outline(&board.elements));
    let node = |id: &str| list["nodes"].as_array().unwrap().iter().find(|node| node["id"] == id).unwrap().clone();
    assert_eq!((&node("page")["print_width_mm"], &node("membrane")["shape"]), (&json!(183.0), &json!("membrane")));
    assert!(node("hill")["kind"] == "formula" && node("loss")["tex"] == "\\frac{a}{b}");
}

#[test]
fn mistakes_in_a_figure_name_the_item() {
    let node = |extra: serde_json::Value| {
        let mut node = json!({ "id": "MEK", "label": "MEK", "at": [0, 0] });
        node.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        json!({ "nodes": [node, { "id": "ERK", "label": "ERK", "at": [1, 0] }], "edges": [{ "from": "MEK", "to": "ERK" }] })
    };
    assert!(compile(&figure(node(json!({})))).is_ok());
    for (spec, wanted) in [
        (node(json!({ "shape": "blob" })), "Node `MEK`: unknown shape `blob`"),
        (node(json!({ "lable": "x" })), "Node `MEK`: unknown field `lable`"),
        (node(json!({ "at": [0] })), "Node `MEK`: `at` must be [column, row]"),
        (node(json!({ "label": null, "tex": "\\frac{1}{" })), "Node `MEK`: the formula could not be typeset"),
        (node(json!({ "id": "ERK" })), "the id `ERK` is used twice"),
        (node(json!({ "fill": "red-ish" })), "Node `MEK`: `fill` must be a color"),
        (json!({ "nodes": [{ "id": "A", "at": [0, 0] }], "edges": [{ "from": "A", "to": "B" }] }), "Edge `A` → `B`: there is no node or region `B`"),
        (json!({ "panels": [{ "id": "c", "axes": {} }] }), "Panel `c`: `axes` is not supported"),
        (json!({ "panels": [{ "id": "c" }] }), "Panel `c` has no nodes or regions"),
        (json!({ "regions": [{ "id": "r", "from": [2, 0], "to": [1, 1] }] }), "Region `r`: `to` must be to the right"),
    ] {
        let error = compile(&figure(spec)).unwrap_err();
        assert!(error.contains(wanted), "{error}");
    }
}
