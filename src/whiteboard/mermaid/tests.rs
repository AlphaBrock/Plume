//! 移植自白板插件的导入测试，解析换成了 `mermaid-svg`：断言保持原样，只按它的写法调整了
//! 伪状态的 id（`__start_1`、`__end_1`）和类注解的显示（«interface»，与 Mermaid 一致）。

use super::*;
use crate::whiteboard::codec::file;
use crate::whiteboard::core::layout::{self, tests::measure};
use crate::whiteboard::core::model::{Bind, Color, FillStyle, Rect, StrokeStyle, Vec2};
use crate::whiteboard::core::route;
use crate::whiteboard::interaction::editor::{Button, Editor, Modifiers};
use crate::whiteboard::render;

const FLOW: &str = "flowchart LR\n  A[开始] --> B{判断}\n  B -->|是| C(完成)\n  B -.-> D((结束))\n  subgraph 分组\n    C\n  end\n";

fn shapes(source: &str) -> Vec<Element> {
    render(source).unwrap_or_else(|error| panic!("{source}: {error}")).to_elements(Style::default(), measure)
}

#[test]
fn flowchart_becomes_shapes_arrows_and_frames() {
    let diagram = render(FLOW).unwrap();
    assert!(diagram.editable());
    let elements = diagram.to_elements(Style::default(), measure);
    let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap();
    assert_eq!((find("node-A").kind, find("node-A").text.as_str()), (Kind::Rectangle, "开始"));
    assert_eq!(find("node-B").kind, Kind::Diamond);
    assert!(find("node-C").style.round);
    assert_eq!(find("node-D").kind, Kind::Ellipse);
    assert_eq!(find("frame-0").text, "分组");

    let arrows: Vec<&Element> = elements.iter().filter(|element| element.kind == Kind::Arrow).collect();
    assert_eq!(arrows.len(), 3);
    let first = arrows.iter().find(|arrow| arrow.start_bind.as_ref().is_some_and(|bind| bind.id == "node-A")).unwrap();
    assert_eq!(first.end_bind.as_ref().unwrap().id, "node-B");
    assert!(first.end_head.is_some() && first.start_head.is_none());
    assert!(arrows.iter().any(|arrow| arrow.style.stroke_style == StrokeStyle::Dashed));
    // 连线上的字写在线上，不是单独的文字
    assert!(arrows.iter().any(|arrow| arrow.text == "是" && arrow.style.font_size < NODE_FONT_SIZE));
    assert!(!elements.iter().any(|element| element.kind == Kind::Text));
}

#[test]
fn a_mistyped_time_neither_hangs_nor_makes_an_endless_chart() {
    let chart = |end: &str| format!("gantt\ndateFormat x\nexcludes 1704844800000\nsection A\nX :a1, 1704067200000, {end}\n");
    let laid = |source: String| render(&source).and_then(|diagram| lay_out(&diagram, Style::default()));
    assert!(laid(chart("1706745600000")).is_ok());
    assert!(laid(chart("1704067200000000000000")).is_err());
    assert!(laid("gantt\ndateFormat YYYY-MM-DD\nsection A\nX :a1, 2024-01-01, 99999999999999d\n".into()).is_err());
}

#[test]
fn links_to_subgraphs_with_the_same_title_reach_the_right_one() {
    let source = "flowchart TB
  subgraph A[中心A]
    subgraph A1[区域]
      a1[甲]
    end
    a2[乙]
  end
  subgraph B[中心B]
    subgraph B1[区域]
      b1[丙]
    end
    b2[丁]
  end
  A1 --> a2
  B1 --> b2
";
    let elements = shapes(source);
    let frame_of = |text: &str| {
        let node = elements.iter().find(|element| element.text == text).unwrap();
        elements
            .iter()
            .filter(|frame| frame.kind == Kind::Frame && frame.text == "区域")
            .find(|frame| frame.bounds().contains(node.center()))
            .unwrap()
    };
    for (inside, target) in [("甲", "乙"), ("丙", "丁")] {
        let frame = frame_of(inside).bounds();
        let target = elements.iter().find(|element| element.text == target).unwrap();
        let arrow = elements
            .iter()
            .find(|element| element.kind == Kind::Arrow && element.end_bind.as_ref().is_some_and(|bind| bind.id == target.id))
            .unwrap();
        let start = arrow.absolute_points()[0];
        assert!(frame.expanded(1.).contains(start), "{target:?} 的线应该从它那边的“区域”出发");
    }
}

#[test]
fn other_diagrams_become_one_picture() {
    let diagram = render("pie title Pets\n  \"Dogs\" : 386\n  \"Cats\" : 85\n").unwrap();
    assert!(!diagram.editable());
    let elements = diagram.to_elements(Style::default(), measure);
    assert_eq!(elements.len(), 1);
    let element = &elements[0];
    assert_eq!(element.kind, Kind::Image);
    assert_eq!((element.width, element.height), (diagram.width, diagram.height));
    let picture = element.picture.as_ref().unwrap();
    assert_eq!(picture.mime, SVG_MIME);
    assert!(render::picture::rasterize(picture, 200, 100).is_some());
}

/// 作为图片放进来的那些图，和自己转成图形的甘特图、象限图、时间线。
#[test]
fn many_diagram_types_render() {
    for source in [
        "pie title Pets\n  \"Dogs\" : 386\n  \"Cats\" : 85\n",
        "mindmap\n  root((mindmap))\n    Origins\n    Tools\n",
        "journey\n  title Day\n  section Work\n    Code: 5: Me\n",
        "gitGraph\n  commit\n  branch dev\n  commit\n  checkout main\n  merge dev\n",
    ] {
        let diagram = render(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert!(diagram.width > 0. && diagram.height > 0., "{source}");
        assert!(render::picture::parse_svg(diagram.svg.as_bytes()).is_some(), "{source}");
    }
    for source in [
        "classDiagram\n  Animal <|-- Duck\n  class Animal {\n    +int age\n    +run()\n  }\n",
        "stateDiagram-v2\n  [*] --> Still\n  Still --> Moving\n  Moving --> [*]\n",
        "gantt\n  title Plan\n  dateFormat YYYY-MM-DD\n  section A\n  Task one :a1, 2024-01-01, 30d\n",
        "quadrantChart\n  quadrant-1 A\n  P: [0.5, 0.5]\n",
        "timeline\n  title History\n  2020 : First\n  2021 : Second\n",
    ] {
        let diagram = render(source).unwrap();
        assert!(diagram.editable() && !diagram.to_elements(Style::default(), measure).is_empty(), "{source}");
    }
}

#[test]
fn state_diagrams_keep_their_start_end_choice_and_fork_marks() {
    let source = "stateDiagram-v2
  [*] --> Still
  Still --> [*]
  Still --> Moving : push
  state Moving {
    [*] --> Slow
  }
  state c <<choice>>
  Still --> c
  c --> Moving
  state f <<fork>>
  Still --> f
  Still --> Still : wait
  state \"Long name\" as W
  Still --> W
  Idle --> Still
  Idle : waiting for input
  note right of Still : resting
";
    let diagram = render(source).unwrap();
    assert!(diagram.editable());
    let elements = diagram.to_elements(Style::default(), measure);
    let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap_or_else(|| panic!("{id}"));
    let starting = |prefix: &str| elements.iter().find(|element| element.id.starts_with(prefix)).unwrap_or_else(|| panic!("{prefix}"));
    // 起点是实心圆
    let start = starting("node-__start_");
    assert!(start.kind == Kind::Ellipse && start.style.fill == FillStyle::Solid && start.text.is_empty());
    // 终点是圆圈里一个实心圆，编成一组
    let ring = elements.iter().find(|element| element.id.starts_with("node-__end_") && !element.id.ends_with("-dot")).unwrap();
    let dot = find(&format!("{}-dot", ring.id));
    assert!(!ring.groups.is_empty() && ring.groups == dot.groups && ring.bounds().contains_rect(dot.bounds()));
    // 选择是不写字的小菱形，分叉是实心横条
    assert!(find("node-c").kind == Kind::Diamond && find("node-c").text.is_empty());
    let fork = find("node-f");
    assert!(fork.width > fork.height * 4. && fork.style.fill == FillStyle::Solid);
    // 复合状态是画框；起了名字、写了说明的状态显示名字和说明
    assert!(elements.iter().any(|element| element.kind == Kind::Frame && element.text == "Moving"));
    assert_eq!(find("node-W").text, "Long name");
    assert_eq!(find("node-Idle").text, "waiting for input");
    // 自己连自己绕一个环，字在线上
    let wait = elements.iter().find(|element| element.kind.is_linear() && element.text == "wait").unwrap();
    assert_eq!(wait.absolute_points().len(), 5);
    // 注释放在状态旁边，不压着它
    let (note, still) = (find("note-0"), find("node-Still").bounds());
    assert_eq!(note.text, "resting");
    assert!(!note.bounds().intersects(still) && (note.y - still.y).abs() < still.h);
}

#[test]
fn class_diagrams_become_boxes_with_uml_ends() {
    let source = "classDiagram
  class Animal {
    <<interface>>
    +int age
    +isMammal() bool
  }
  Animal <|-- Duck
  Duck *-- Egg : lays
  Duck o-- Pond
  Duck ..> Water
  Client \"1\" --> \"0..*\" Duck : owns
  class Duck {
    +List~Feather~ feathers
  }
";
    let diagram = render(source).unwrap();
    assert!(diagram.editable());
    let elements = diagram.to_elements(Style::default(), measure);
    let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap_or_else(|| panic!("{id}"));
    // 注解、名字、属性、方法分开，整个类编成一组
    assert_eq!(find("node-Animal-title-0").text, "«interface»");
    assert_eq!(find("node-Animal-title-1").text, "Animal");
    assert_eq!(find("node-Animal-section-0").text, "+int age");
    assert!(find("node-Animal-section-1").text.starts_with("+isMammal()"));
    let parts: Vec<&Element> = elements.iter().filter(|element| element.id.starts_with("node-Animal")).collect();
    assert!(parts.len() == 7 && parts.iter().all(|part| part.groups == parts[0].groups && !part.groups.is_empty()));
    // 泛型写成尖括号
    assert_eq!(find("node-Duck-section-0").text, "+List<Feather> feathers");
    // 引号里写 0..* 不会拆出别的类
    assert!(elements.iter().all(|element| !element.id.contains('"')));
    let texts: Vec<&str> = elements.iter().filter(|element| element.kind == Kind::Text).map(|element| element.text.as_str()).collect();
    assert!(texts.contains(&"1") && texts.contains(&"0..*"), "{texts:?}");
    // 数量和它那头的类一组，拖类时跟着走
    let many = elements.iter().find(|element| element.kind == Kind::Text && element.text == "0..*").unwrap();
    assert!(!many.groups.is_empty() && many.groups == find("node-Duck").groups);
    assert_eq!(elements.iter().find(|element| element.kind == Kind::Text && element.text == "1").unwrap().groups, find("node-Client").groups);
    // 两头的样子：继承是空心三角，组合实心菱形，聚合空心菱形，依赖是虚线箭头
    let end_at = |from: &str, to: &str| {
        let line = elements
            .iter()
            .find(|element| {
                let ids = (element.start_bind.as_ref().map(|bind| bind.id.as_str()), element.end_bind.as_ref().map(|bind| bind.id.as_str()));
                ids == (Some(from), Some(to)) || ids == (Some(to), Some(from))
            })
            .unwrap_or_else(|| panic!("{from} {to}"));
        let at_from = line.start_bind.as_ref().is_some_and(|bind| bind.id == from);
        (if at_from { line.start_head } else { line.end_head }, line.style.stroke_style)
    };
    assert_eq!(end_at("node-Animal", "node-Duck").0, Some(Head::TriangleOutline));
    assert_eq!(end_at("node-Duck", "node-Egg").0, Some(Head::Diamond));
    assert_eq!(end_at("node-Duck", "node-Pond").0, Some(Head::DiamondOutline));
    assert_eq!(end_at("node-Water", "node-Duck"), (Some(Head::Arrow), StrokeStyle::Dashed));
}

/// 类图的 style 写填充、描边、线宽、字的颜色；classDef 加 cssClass 或 class X:::名字分样式类，
/// classDef default 给所有类。
#[test]
fn class_styles_are_applied() {
    let source = "classDiagram
    class User {
        +String username
        +login()
    }
    class Post
    class Tag:::hot {
        +String name
    }
    User \"1\" -- \"*\" Post : creates
    Post --> Tag
    classDef hot fill:#ffe3e3,stroke:#c92a2a
    cssClass \"Post\" hot
    style User fill:#e1f5fe,stroke:#01579b,stroke-width:2px,color:#01579b
";
    let elements = shapes(source);
    let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap_or_else(|| panic!("{id}"));
    let color = |hex: &str| Color::parse(hex).unwrap();
    let user = find("node-User");
    assert_eq!((user.style.background, user.style.stroke, user.style.stroke_width), (Some(color("#e1f5fe")), color("#01579b"), 2.));
    // 名字、成员、分隔线都用写的颜色
    for id in ["node-User-title-0", "node-User-section-0", "node-User-section-1", "node-User-divider-0"] {
        assert_eq!(find(id).style.stroke, color("#01579b"), "{id}");
    }
    // cssClass、class X:::名字 分到的样式类
    for id in ["node-Post", "node-Tag"] {
        assert_eq!((find(id).style.background, find(id).style.stroke), (Some(color("#ffe3e3")), color("#c92a2a")), "{id}");
    }
    // 样式语句不会变成类，:::名字 不算类名
    assert!(
        elements.iter().all(|element| !element.id.contains(':') && !element.id.contains("classDef") && !element.id.contains("hot")),
        "{:?}",
        elements.iter().map(|element| &element.id).collect::<Vec<_>>()
    );
    assert_eq!(find("node-Tag-section-0").text, "+String name");
    // classDef default 给所有类，单独写的盖住它
    let elements = shapes("classDiagram\n  A --> B\n  classDef default fill:#fff9db\n  style B fill:#d3f9d8\n");
    let fill = |id: &str| elements.iter().find(|element| element.id == id).unwrap().style.background;
    assert_eq!((fill("node-A"), fill("node-B")), (Some(color("#fff9db")), Some(color("#d3f9d8"))));
}

#[test]
fn written_names_and_markdown_strings_do_not_become_odd_nodes() {
    let boxes = shapes("classDiagram\n  class Animal[\"Animal<br>base\"] {\n    +String name\n  }\n  class Car[\"Car with *! symbols\"]\n  Animal --> Car\n");
    assert!(
        boxes.iter().all(|element| !element.id.contains('"') && !element.id.contains('[')),
        "{:?}",
        boxes.iter().map(|element| &element.id).collect::<Vec<_>>()
    );
    let title: Vec<&str> = boxes.iter().filter(|element| element.id.starts_with("node-Animal-title")).map(|element| element.text.as_str()).collect();
    assert_eq!(title, vec!["Animal", "base"]);
    assert!(boxes.iter().any(|element| element.id == "node-Car-title-0" && element.text == "Car with *! symbols"));
    let flow = shapes("flowchart LR\n  a(\"`The **cat**\nin the hat`\") --> b\n");
    assert!(flow.iter().all(|element| !element.id.contains('"') && !element.id.contains('`')));
    assert!(flow.iter().any(|element| element.id == "node-a" && element.text.contains("The cat") && !element.text.contains('*')));
}

#[test]
fn class_notes_namespaces_and_line_breaks_are_kept() {
    let source = "classDiagram
  note \"From Duck till Zebra\"
  Animal <|-- Duck
  note for Duck \"can fly\\ncan swim<br/>can dive\"
  namespace Shapes {
    class Triangle
    class Square {
      +int side<br>in cm
      +area() float
    }
  }
  Triangle --> Square
  note for Triangle \"uses --> Circle\"
";
    let elements = shapes(source);
    let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap_or_else(|| panic!("{id}"));
    // 注释里写的 --> 不会拆出类来
    assert!(elements.iter().all(|element| element.id != "node-Circle"));
    assert_eq!(find("note-0").text, "From Duck till Zebra");
    assert_eq!(find("note-1").text, "can fly\ncan swim\ncan dive");
    assert_eq!(find("note-1").style.background, Some(NOTE_FILL));
    // 说的是哪个类就用虚线连到哪个类，单独的注释不连
    let link = find("note-1-link");
    assert_eq!((link.kind, link.start_head, link.end_head, link.style.stroke_style), (Kind::Arrow, None, None, StrokeStyle::Dashed));
    assert_eq!(link.start_bind.as_ref().map(|bind| bind.id.as_str()), Some("note-1"));
    assert_eq!(link.end_bind.as_ref().map(|bind| bind.id.as_str()), Some("node-Duck"));
    assert!(elements.iter().all(|element| element.id != "note-0-link"));
    assert_eq!(find("note-2-link").end_bind.as_ref().map(|bind| bind.id.as_str()), Some("node-Triangle"));
    // 命名空间是框住里面的类的画框，框里的类的注释也在框里
    let frame = elements.iter().find(|element| element.kind == Kind::Frame).unwrap();
    assert_eq!(frame.text, "Shapes");
    for id in ["node-Triangle", "node-Square", "note-2"] {
        assert!(frame.bounds().contains_rect(find(id).bounds()), "{id}");
    }
    for id in ["node-Duck", "node-Animal", "note-0", "note-1"] {
        assert!(!frame.bounds().intersects(find(id).bounds()), "{id}");
    }
    // 成员里的 <br> 是换行
    assert_eq!(find("node-Square-section-0").text, "+int side\nin cm");
    // 注释、命名空间写了一半不出错
    for half in ["classDiagram\n  note for", "classDiagram\n  note for A", "classDiagram\n  note \"abc", "classDiagram\n  namespace X {\n    class A {\n", "classDiagram\n  namespace {\n  }\n  }\n"] {
        let _ = render(half).map(|diagram| diagram.to_elements(Style::default(), measure));
    }
}

#[test]
fn state_notes_written_over_several_lines_are_kept() {
    let source = "stateDiagram-v2
  [*] --> Still
  Still --> Moving
  note left of Moving
    first line
    second line
  end note
  note right of Still : short
";
    let elements = shapes(source);
    let texts: Vec<&str> = elements.iter().filter(|element| element.id.starts_with("note-")).map(|element| element.text.as_str()).collect();
    assert!(texts.contains(&"first line\nsecond line") && texts.contains(&"short"), "{texts:?}");
    // 正文里的字不会变成状态
    assert!(elements.iter().all(|element| !element.id.contains("first") && !element.id.contains("end note")));
    // 写在复合状态上的放在画框旁边
    let composite = shapes("stateDiagram-v2\n  [*] --> Busy\n  state Busy {\n    [*] --> Working\n  }\n  note right of Busy\n    kept\n  end note\n");
    let note = composite.iter().find(|element| element.id == "note-0").expect("note on a composite state");
    let frame = composite.iter().find(|element| element.kind == Kind::Frame).unwrap();
    assert_eq!(note.text, "kept");
    assert!(note.x >= frame.bounds().right() && !note.bounds().intersects(frame.bounds()));
}

/// 转出来的图形存进文件再读回来不走样：折返的箭头、编号的白字、编组、端点都在。两次导入的编组也不会混在一起。
#[test]
fn imported_diagrams_survive_saving_and_a_second_import() {
    let sources = [
        "erDiagram\n  A ||--o{ B : has\n  A {\n    int id PK\n  }\n  A ||--o{ A : parent\n",
        "classDiagram\n  Animal <|-- Duck\n  Duck *-- Egg : lays\n  Client \"1\" --> \"0..*\" Duck\n  Duck --> Duck : self\n  class Duck {\n    +swim()\n  }\n",
        "stateDiagram-v2\n  [*] --> A\n  A --> [*]\n  A --> A : again\n  state f <<fork>>\n  A --> f\n",
        "stateDiagram-v2\n  [*] --> A\n  note left of A\n    first\n    second\n  end note\n",
        "classDiagram\n  namespace Shapes {\n    class Square {\n      +int side<br>in cm\n    }\n    class Circle\n  }\n  Square --> Circle\n  note for Square \"four sides\\nall equal\"\n  note \"just a note\"\n",
        "sequenceDiagram\n  autonumber\n  actor U\n  U->>+S: hi\n  S->>S: think\n  S-->>-U: ok\n  loop again\n    U-)S: ping\n  end\n  Note over U,S: done\n",
    ];
    for source in sources {
        let elements = shapes(source);
        let loaded = file::load(&file::save(&elements, measure)).unwrap().elements;
        for element in &elements {
            let back = loaded.iter().find(|other| other.id == element.id).unwrap_or_else(|| panic!("{} lost", element.id));
            assert_eq!(
                (back.kind, back.text.as_str(), &back.groups, back.start_head, back.end_head, back.text_color, back.style.arrow),
                (element.kind, element.text.as_str(), &element.groups, element.start_head, element.end_head, element.text_color, element.style.arrow),
                "{}",
                element.id
            );
            let (before, after) = (element.absolute_points(), back.absolute_points());
            assert_eq!(before.len(), after.len(), "{}", element.id);
            assert!(before.iter().zip(&after).all(|(a, b)| (*a - *b).length() < 0.01), "{} {before:?} {after:?}", element.id);
        }
        // 同一张图导入两次：点一张表只选中这一次导入的
        let mut editor = Editor::new(measure, 7);
        editor.insert_in_view(elements.clone(), vec2(800., 600.));
        let first: Vec<String> = editor.elements.iter().map(|element| element.id.clone()).collect();
        editor.insert_in_view(elements.clone(), vec2(800., 600.));
        let groups = |editor: &Editor, ids: &[String]| -> Vec<String> {
            editor.elements.iter().filter(|element| ids.contains(&element.id)).flat_map(|element| element.groups.clone()).collect()
        };
        let second: Vec<String> = editor.elements.iter().map(|element| element.id.clone()).filter(|id| !first.contains(id)).collect();
        let (old, new) = (groups(&editor, &first), groups(&editor, &second));
        assert!(!new.is_empty() && new.iter().all(|group| !old.contains(group)), "{source}");
    }
}

#[test]
fn layers_leave_room_for_the_words_on_links() {
    let label = measure("a rather long label", NODE_FONT_SIZE * EDGE_LABEL_RATIO, Style::default().font);
    for (source, wide) in [
        ("flowchart LR\n  a[A] -- a rather long label --> b[B]\n", true),
        ("flowchart TD\n  a[A] -- a rather long label --> b[B]\n", false),
    ] {
        let elements = shapes(source);
        let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap().bounds();
        let (a, b) = (find("node-a"), find("node-b"));
        // 左右排时字横在两个节点之间，空要比字宽；上下排时比字高
        let (gap, need) = if wide { (b.x - a.right(), label.0) } else { (b.y - a.bottom(), label.1) };
        assert!(gap > need, "{source}: {gap} {need}");
    }
}

/// 线上的字互相不压，也不压在别的节点上：两个状态之间来回的线、两张表之间并排的关系、
/// 从命名空间里两个东西中间的窄缝穿过去的线。
#[test]
fn words_on_links_cover_neither_each_other_nor_other_shapes() {
    let sources = [
        "stateDiagram-v2\n  [*] --> Still\n  Still --> [*] : done\n  Still --> Moving : push\n  Moving --> Still : stop\n  Moving --> Crash : hit hard\n  Crash --> Moving : repair\n  Crash --> [*] : scrap\n",
        "erDiagram\n  CUSTOMER ||--o{ ORDER : places\n  CUSTOMER ||--o{ ORDER : cancels\n  ORDER ||--|{ LINE-ITEM : contains\n",
        "classDiagram\n  Animal <|-- Duck\n  namespace Shapes {\n    class Triangle\n    class Square\n  }\n  Triangle --> Square\n  Duck --> Square : draws\n  note for Square \"a square\"\n",
    ];
    for source in sources {
        let elements = shapes(source);
        let labels: Vec<(&Element, Rect)> = elements
            .iter()
            .filter(|element| element.kind.is_linear() && !element.text.is_empty())
            .map(|element| (element, layout::label_box(element, &layout::layout(element, measure), measure)))
            .collect();
        assert!(!labels.is_empty());
        for (index, (first, area)) in labels.iter().enumerate() {
            for (second, other) in &labels[index + 1..] {
                assert!(!area.intersects(*other), "{} {} {source}", first.text, second.text);
            }
            let ends = [&first.start_bind, &first.end_bind].map(|bind| bind.as_ref().map(|bind| bind.id.clone()));
            for shape in elements.iter().filter(|element| element.kind.is_shape() && (element.id.starts_with("node-") || element.id.starts_with("note-"))) {
                if !ends.contains(&Some(shape.id.clone())) {
                    assert!(!area.intersects(shape.bounds()), "{} on {} {source}", first.text, shape.id);
                }
            }
        }
    }
}

#[test]
fn configuration_written_over_several_lines_is_not_the_diagram() {
    let source = "%% note\n%%{init: {\n  'gantt': {\n    'axisFormat': '%b %Y'\n  }\n}}%%\ngantt\n  A :a, 2024-01-01, 3d\n";
    let (body, config) = split_config(source);
    assert!(body.contains("gantt") && !body.contains("axisFormat") && config.contains("axisFormat"));
    assert!(render(source).unwrap().editable());
    let (body, config) = split_config("---\ntitle: x\nconfig:\n  theme: dark\n---\nflowchart LR\n  A --> B\n");
    assert!(body.trim_start().starts_with("flowchart") && config.contains("theme"));
    // 写了配置的流程图照样转成图形
    assert!(render("---\ntitle: x\n---\nflowchart LR\n  A --> B\n").unwrap().editable());
}

#[test]
fn mistakes_are_reported_instead_of_crashing() {
    assert!(render("").is_err());
    assert!(render("this is not a diagram").is_err());
    // 只写了个开头的 ER 图还没有表，不当成能编辑的图
    assert!(render("erDiagram\n").map_or(true, |diagram| !diagram.editable()));
}

#[test]
fn entities_and_generics_read_as_written() {
    assert_eq!(entities("say #quot;hi#quot; #35;1 #x2665; #nope"), "say \"hi\" #1 ♥ #nope");
    assert_eq!(generics("Map~string, List~int~~"), "Map<string, List<int>>");
    assert_eq!(plain("a\\nb<br/>c"), "a\nb\nc");
}

/// 插件用户给的那张图：classDef 的颜色要带进来，连线要横平竖直。
#[test]
fn class_styles_and_clean_edges() {
    let elements = render(include_str!("styled_flow.mmd")).unwrap().to_elements(Style::default(), measure);
    let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap();
    let first = find("node-A");
    assert_eq!(first.style.background, Color::parse("#E3F2FD"));
    assert_eq!(Some(first.style.stroke), Color::parse("#1E88E5"));
    assert_eq!(first.text_color, Color::parse("#0D47A1"));
    assert_eq!(find("node-C1").style.stroke_style, StrokeStyle::Dashed);
    assert_eq!(find("node-C1").style.stroke_width, 1.5);
    let frame = elements.iter().find(|element| element.kind == Kind::Frame && element.text.starts_with("3.")).unwrap();
    assert_eq!(frame.style.background, Color::parse("#FFF3E0"));
    assert_eq!(Some(frame.frame_color()), Color::parse("#FB8C00"));
    // 2 和 3 在同一层，4 在它们下面
    assert!(find("node-B").y < find("node-D1").y && frame.y + frame.height < find("node-D1").y);
    let arrows: Vec<&Element> = elements.iter().filter(|element| element.kind == Kind::Arrow).collect();
    assert_eq!(arrows.len(), 16);
    for arrow in arrows {
        assert!(arrow.points.len() <= 4, "{:?}", arrow.points);
        assert!(arrow.points.windows(2).all(|pair| (pair[0].x - pair[1].x).abs() < 0.01 || (pair[0].y - pair[1].y).abs() < 0.01));
        assert!(arrow.start_bind.is_some() && arrow.end_bind.is_some());
    }
}

/// 复杂的图（带子图的长流程图、嵌套子图、类图、ER、时序图、转成图片的饼图）混着反复导入：
/// 每两次导入占的地方都不重叠，还留着间距；最后一次导入在视野里。
#[test]
fn complex_diagrams_imported_again_and_again_never_overlap() {
    const REPRO: &str = r#"flowchart LR
    subgraph MainPlaybook["Primary Playbook: SO{C}² Heartbeat"]
        A["Cron Scheduler\n(Scheduled Trigger)"] --> B["Generate Body\n(Expression Evaluator\nBuild OCSF Fields)"]
        B --> C["Send Heartbeat\n(HTTP Client Processor\nHTTPS + mTLS POST)"]
        C -->|"HTTP 2xx Success"| D["Notify Team\n(Success Confirmation Email)"]
        D --> E["Trash 1\n(End)"]
    end
    C -->|"HTTPS + mTLS\nTCP 10001 /ingest/http"| SOC2["SO{C}² Alert Ingestion Gateway\n(siem-tip-soc-test.eid.local)"]
    C -.->|"Timeout / mTLS Failure / Non-2xx\nRouted to Error Records"| ERR["Write to Another Pipeline\n(SDC RPC -> localhost:22222\nappId: soc2_error_notify)"]
    subgraph ErrorPlaybook["Error Notification Playbook"]
        F["SDC RPC\n(Listening on Port 22222)"] --> G["Notify Team\n(Failure Alert Email)"]
        G --> H["Trash 1\n(End)"]
    end
    ERR -->|"Error Record Transfer via RPC"| F
    D -->|"SMTP 587"| SMTP["Mail Relay Server\n(smtp.eid.local)"]
    G -->|"SMTP 587"| SMTP
"#;
    let sources = [
        REPRO,
        "flowchart TB\n  subgraph outer[外层]\n    subgraph inner[内层]\n      a --> b\n    end\n    b --> c\n    subgraph side[旁边]\n      d --> e\n    end\n  end\n  c --> d\n  e -->|回去| a\n  x[外面] --> outer\n",
        "classDiagram\n  namespace Shapes {\n    class Shape {\n      <<interface>>\n      +area() float\n    }\n    class Square\n    class Circle\n  }\n  Shape <|.. Square\n  Shape <|.. Circle\n  Canvas \"1\" o-- \"*\" Shape : holds\n  Canvas --> Renderer\n  Renderer ..> Shape : draws\n  note for Canvas \"one per board\"\n",
        "erDiagram\n  CUSTOMER ||--o{ ORDER : places\n  ORDER ||--|{ LINE : contains\n  PRODUCT ||--o{ LINE : \"ordered in\"\n  CUSTOMER {\n    int id PK\n    string name\n  }\n  ORDER {\n    int id PK\n    int customer FK\n  }\n",
        "sequenceDiagram\n  autonumber\n  actor U\n  U->>+S: hi\n  S->>D: query\n  D-->>S: rows\n  S-->>-U: ok\n  loop again\n    U-)S: ping\n  end\n  Note over U,D: done\n",
        "pie title 宠物\n  \"狗\" : 386\n  \"猫\" : 85\n  \"兔\" : 15\n",
        FLOW,
    ];
    let viewport = vec2(1200., 800.);
    let mut editor = Editor::new(measure, 7);
    let mut imports: Vec<Vec<String>> = Vec::new();
    for round in 0..3 {
        for source in sources {
            let before: Vec<String> = editor.elements.iter().map(|element| element.id.clone()).collect();
            editor.insert_in_view(shapes(source), viewport);
            let added: Vec<String> = editor.elements.iter().map(|element| element.id.clone()).filter(|id| !before.contains(id)).collect();
            assert!(!added.is_empty(), "round {round}: {source}");
            imports.push(added);
            // 刚放进来的整个在视野里
            let area = render::extent(editor.elements.iter().filter(|element| imports.last().unwrap().contains(&element.id))).unwrap();
            let (top_left, bottom_right) = (editor.camera.to_scene(Vec2::default()), editor.camera.to_scene(viewport));
            assert!(
                area.x >= top_left.x - 0.5 && area.y >= top_left.y - 0.5 && area.right() <= bottom_right.x + 0.5 && area.bottom() <= bottom_right.y + 0.5,
                "round {round}: {area:?} not in view {top_left:?}..{bottom_right:?}"
            );
        }
    }
    let areas: Vec<_> = imports
        .iter()
        .map(|ids| render::extent(editor.elements.iter().filter(|element| ids.contains(&element.id))).unwrap())
        .collect();
    for (index, first) in areas.iter().enumerate() {
        for (other, second) in areas.iter().enumerate().skip(index + 1) {
            assert!(!first.expanded(39.).intersects(*second), "import {index} {first:?} overlaps import {other} {second:?}");
        }
    }
    // 不会越放越散：全部放下后的范围不比把它们排成一行还大
    let all = areas.iter().copied().reduce(|a, b| a.union(b)).unwrap();
    let row: f32 = areas.iter().map(|area| area.w + 40.).sum();
    assert!(all.w.max(all.h) < row, "{all:?} wider than one row {row}");
}

/// 一条主流程和一个出错处理的子图，框里框外互相连着，线上的字有长有短。
const PLAYBOOK: &str = "flowchart LR
  subgraph main[主流程]
    s1[定时触发] --> s2[查询告警] --> s3[拆分记录] --> s4[解析内容] --> s5{在白名单里}
    s5 -->|没有命中| s6[丢弃]
    s5 -->|命中| s7[归类] --> s8[拆分字段] --> s9[套用模板] --> s10[发送告警]
    s10 -->|成功| s11[通知成功] --> s12[结束]
  end
  s10 -->|HTTPS + mTLS<br>TCP 10001 /ingest/http| gateway[告警网关]
  s10 -.->|失败时把出错的记录发过去| entry
  beat[心跳流程] -.->|失败时把出错的记录发过去| entry
  subgraph errors[错误通知]
    entry[接收错误] --> pick[按来源分流]
    pick -->|来自心跳| e1[通知心跳失败]
    pick -->|来自告警| e2[通知告警失败]
    e1 --> t1[结束]
    e2 --> t2[落盘]
  end
  e1 -->|SMTP| mail[邮件服务器]
  e2 -->|SMTP| mail
";

/// 线拐几次、多长，从哪个节点到哪个节点。
fn wires(elements: &[Element]) -> Vec<(String, String, f32, usize)> {
    let id = |bind: &Option<Bind>| bind.as_ref().unwrap().id.clone();
    elements
        .iter()
        .filter(|element| element.kind == Kind::Arrow)
        .map(|wire| {
            let length = wire.points.windows(2).map(|pair| (pair[1] - pair[0]).length()).sum();
            (id(&wire.start_bind), id(&wire.end_bind), length, wire.points.len() - 2)
        })
        .collect()
}

#[test]
fn links_across_subgraphs_stay_short() {
    let elements = shapes(PLAYBOOK);
    let wires = wires(&elements);
    assert_eq!(wires.len(), 21);
    let area = render::extent(&elements).unwrap();
    // 以前子图当成一整块排：框外的节点排到大框的中间那一层去，连线横穿整张图
    for (from, to, length, bends) in &wires {
        assert!(*length < 700. && *length < area.w / 4., "{from} -> {to}: {length} of {}", area.w);
        assert!(*bends <= 4, "{from} -> {to} bends {bends} times");
    }
    // 一条直线上的几步就是直线，层和层之间不因为别处的字很长而拉开
    let chain = wires.iter().filter(|(from, to, ..)| ["node-s1", "node-s2", "node-s3", "node-s4", "node-s7", "node-s8"].contains(&from.as_str()) && to != "node-s6");
    for (from, to, length, bends) in chain {
        assert!(*bends == 0 && *length < 100., "{from} -> {to}: {length}, {bends} bends");
    }
    // 连到出错入口的两个节点紧挨着它的上一层，不在主流程的开头
    let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap().bounds();
    let entry = find("node-entry");
    for near in ["node-s10", "node-beat"] {
        assert!(entry.x > find(near).right() && entry.x - find(near).right() < 400., "{near}");
    }
}

#[test]
fn words_sit_on_their_own_line_clear_of_everything() {
    for source in [PLAYBOOK.to_string(), PLAYBOOK.replace("flowchart LR", "flowchart TB"), PLAYBOOK.replace("flowchart LR", "flowchart BT")] {
        let elements = shapes(&source);
        let nodes: Vec<&Element> = elements.iter().filter(|element| element.id.starts_with("node-")).collect();
        let labels: Vec<(&Element, Rect)> = elements
            .iter()
            .filter(|element| element.kind == Kind::Arrow && !element.text.is_empty())
            .map(|wire| (wire, layout::label_box(wire, &layout::layout(wire, measure), measure)))
            .collect();
        assert_eq!(labels.len(), 10);
        for (index, (wire, label)) in labels.iter().enumerate() {
            assert!(nodes.iter().all(|node| !node.bounds().intersects(*label)), "{} covers a node", wire.text);
            assert!(labels[..index].iter().all(|(_, other)| !other.intersects(*label)), "{} covers other words", wire.text);
            // 别的线不从字上穿过去
            let crossing = elements.iter().filter(|other| other.kind == Kind::Arrow && other.id != wire.id);
            for other in crossing {
                assert!(!route::blocked(&other.absolute_points(), &[*label]), "{} runs through {}", other.id, wire.text);
            }
        }
    }
}

#[test]
fn ends_touch_the_real_edge_of_a_diamond() {
    let elements = shapes("flowchart TB\n  a[开始] --> b{要不要继续}\n  b -->|要| c[继续]\n  b -->|不要| d[停下]\n  d --> b\n");
    let diamond = elements.iter().find(|element| element.id == "node-b").unwrap();
    let mut checked = 0;
    for wire in elements.iter().filter(|element| element.kind == Kind::Arrow) {
        let points = wire.absolute_points();
        for (bind, tip) in [(&wire.start_bind, points[0]), (&wire.end_bind, points[points.len() - 1])] {
            if bind.as_ref().is_some_and(|bind| bind.id == diamond.id) {
                // 稍微往里一点就在菱形里面，稍微往外一点就在外面
                let away = tip - diamond.center();
                assert!(diamond.encloses(diamond.center() + away * 0.97) && !diamond.encloses(diamond.center() + away * 1.03), "{tip:?}");
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 4);
}

#[test]
fn the_editor_keeps_imported_lines_as_they_are() {
    for source in [PLAYBOOK, FLOW] {
        let imported = shapes(source);
        let mut editor = Editor::new(measure, 7);
        editor.insert_in_view(imported.clone(), vec2(1200., 800.));
        // 存下来再打开也一样
        let loaded = file::load(&file::save(&editor.elements, measure)).unwrap().elements;
        for elements in [&editor.elements, &loaded] {
            for (before, after) in imported.iter().zip(elements) {
                assert_eq!((before.kind, &before.points), (after.kind, &after.points), "{}", before.id);
                assert!((before.label_at - after.label_at).abs() < 0.0001);
            }
        }
        // 刚插入的整组是选中的：用鼠标拖走、再用方向键挪一下，线都跟着平移，不重新找路
        let start = editor.elements[0].bounds().center();
        let node = editor.elements.iter().find(|element| element.kind == Kind::Rectangle).unwrap().bounds().center();
        let grab = editor.camera.to_screen(node);
        editor.pointer_down(grab, Button::Left, Modifiers::default(), 1);
        for step in 1..=5 {
            editor.pointer_move(grab + vec2(30., 20.) * step as f32, Modifiers::default());
        }
        editor.pointer_up();
        editor.nudge(vec2(5., 5.));
        assert!((editor.elements[0].bounds().center() - start).length() > 100.);
        for (before, after) in imported.iter().zip(&editor.elements) {
            assert_eq!(before.points.len(), after.points.len(), "{}", before.id);
            assert!(before.points.iter().zip(&after.points).all(|(a, b)| (*a - *b).length() < 0.05), "{} changed its way", before.id);
            assert!((before.label_at - after.label_at).abs() < 0.0001, "{}", before.id);
        }
    }
}

/// Mermaid 文档里的例子：两个子图写得一样，只是一个连到子图本身，一个连到里面的节点。
#[test]
fn subgraph_directions_hold_until_a_node_inside_links_out() {
    let elements = shapes(
        "flowchart LR
  subgraph subgraph1
    direction TB
    top1[top] -->|下一步| bottom1[bottom]
  end
  subgraph subgraph2
    direction TB
    top2[top] --> bottom2[bottom]
  end
  outside --> subgraph1
  outside ---> top2
",
    );
    let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap().bounds();
    assert!(find("node-top1").bottom() < find("node-bottom1").y, "连到子图本身，方向还在");
    assert!(find("node-top2").right() < find("node-bottom2").x, "里面的节点连到外面，跟着整张图");
    let frame = find("frame-0");
    assert!(frame.contains_rect(find("node-top1")) && frame.contains_rect(find("node-bottom1")));
    // 框里的线是直的，字在线上
    let inner = elements.iter().find(|element| element.text == "下一步").unwrap();
    assert_eq!(inner.points.len(), 2);
    let word = layout::label_box(inner, &layout::layout(inner, measure), measure);
    assert!(word.y > find("node-top1").bottom() && word.bottom() < find("node-bottom1").y);
    // 连到子图的线停在边框的左边
    let into = elements.iter().find(|element| element.kind == Kind::Arrow && element.end_bind.is_none()).unwrap();
    assert!((into.absolute_points().last().unwrap().x - frame.x).abs() < 0.1);
}

#[test]
fn formulas_in_nodes_are_typeset_and_simple_ones_stay_text() {
    use crate::whiteboard::render::formula;
    let source = "flowchart LR\n A[\"$\\mathcal{L} = \\frac{1}{N}\\sum_i \\nabla l_i$\"] -->|\"$\\times N$\"| B[\"特征 $H \\times W$\"]\n B --> C{\"$\\frac{a}{b}$\"}\n C --> D[\"$\\frac{1}{$\"]";
    let elements = lay_out(&render(source).unwrap(), Style::default()).unwrap();
    let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap();
    let (shape, loss) = (find("node-A"), find("node-A-formula"));
    assert_eq!(formula::source(loss), Some("\\mathcal{L} = \\frac{1}{N}\\sum_i \\nabla l_i"));
    assert!(shape.text.is_empty() && shape.groups == loss.groups && !shape.groups.is_empty());
    for (shape, inner) in [("node-A", "node-A-formula"), ("node-C", "node-C-formula")] {
        let (shape, inner) = (find(shape), find(inner));
        assert!(inner.bounds().corners().iter().all(|corner| shape.encloses(*corner)), "{}", shape.id);
        assert!((shape.center() - inner.center()).length() < 0.1);
    }
    // 简单的公式还是能改的字，线上的字也是；写错的公式显示源码
    assert_eq!(find("node-B").text, "特征 H × W");
    assert_eq!(elements.iter().find(|element| element.id == "edge-0").unwrap().text, "× N");
    assert!(find("node-D").text.contains("\\frac"));
}

#[test]
fn special_flowchart_shapes_keep_their_look() {
    use crate::whiteboard::core::model::Form;
    let source = "flowchart TD\n A[(数据库)] --> B{{准备}}\n B --> C[/输入数据/]\n C --> D[[子程序]]\n D --> A";
    let elements = lay_out(&render(source).unwrap(), Style::default()).unwrap();
    for (id, form) in [("A", Form::Cylinder), ("B", Form::Hexagon), ("C", Form::Slanted), ("D", Form::Walled)] {
        let shape = elements.iter().find(|element| element.id == format!("node-{id}")).unwrap();
        assert_eq!((shape.kind, shape.form()), (Kind::Rectangle, Some(form)));
        let layout = crate::whiteboard::core::layout::layout(shape, crate::whiteboard::render::measure);
        assert_eq!(layout.lines.len(), 1, "{id}");
        assert!(layout.lines[0].origin.y >= shape.form_inset() * if form == Form::Cylinder { 2. } else { 0. }, "{id}");
    }
}
