//! Mermaid 图表模板：分组、名称和示例源码。示例里的文字跟随界面语言。

use crate::ui::i18n::Locale;

pub(in crate::workspace) struct MermaidTemplate {
    pub(in crate::workspace) label: &'static str,
    pub(in crate::workspace) source: &'static str,
}

/// 新插入图表时用的模板
pub(in crate::workspace) fn default_mermaid_source(locale: Locale) -> &'static str {
    match locale {
        Locale::Chinese => "flowchart LR\n    A[开始] --> B{准备好了？}\n    B -->|是| C[发布]\n    B -->|否| D[继续完善]",
        Locale::English => "flowchart LR\n    A[Start] --> B{Ready?}\n    B -->|Yes| C[Ship]\n    B -->|No| D[Polish]",
    }
}

/// 模板菜单：（分组名称，这一组的模板）
pub(in crate::workspace) fn mermaid_templates(locale: Locale) -> [(&'static str, Vec<MermaidTemplate>); 4] {
    let pick = |label, zh, en| MermaidTemplate {
        label,
        source: match locale {
            Locale::Chinese => zh,
            Locale::English => en,
        },
    };
    [
        (
            locale.text("mermaid_group_flow"),
            vec![
                MermaidTemplate { label: locale.text("mermaid_tpl_flow"), source: default_mermaid_source(locale) },
                pick(
                    locale.text("mermaid_tpl_seq"),
                    "sequenceDiagram\n    participant U as 用户\n    participant S as 服务器\n    U->>S: 请求\n    S-->>U: 响应",
                    "sequenceDiagram\n    participant U as User\n    participant S as Server\n    U->>S: Request\n    S-->>U: Response",
                ),
                pick(
                    locale.text("mermaid_tpl_state"),
                    "stateDiagram-v2\n    state \"草稿\" as Draft\n    state \"审核\" as Review\n    state \"已发布\" as Published\n    [*] --> Draft\n    Draft --> Review\n    Review --> Published\n    Published --> [*]",
                    "stateDiagram-v2\n    [*] --> Draft\n    Draft --> Review\n    Review --> Published\n    Published --> [*]",
                ),
                pick(
                    locale.text("mermaid_tpl_journey"),
                    "journey\n    title 写一篇文档\n    section 准备\n        收集资料: 3: 作者\n        列提纲: 4: 作者\n    section 完成\n        写正文: 5: 作者\n        审阅: 2: 作者, 同事",
                    "journey\n    title Writing a document\n    section Prepare\n        Collect notes: 3: Author\n        Outline: 4: Author\n    section Finish\n        Write: 5: Author\n        Review: 2: Author, Reviewer",
                ),
            ],
        ),
        (
            locale.text("mermaid_group_project"),
            vec![
                pick(
                    locale.text("mermaid_tpl_gantt"),
                    "gantt\n    title 项目计划\n    dateFormat YYYY-MM-DD\n    axisFormat %m-%d\n    section 设计\n        需求分析 :done, a1, 2027-01-04, 4d\n        界面设计 :active, a2, after a1, 5d\n    section 开发\n        编码 :b1, after a2, 8d\n        发布 :milestone, after b1, 0d",
                    "gantt\n    title Project plan\n    dateFormat YYYY-MM-DD\n    axisFormat %m-%d\n    section Design\n        Requirements :done, a1, 2027-01-04, 4d\n        Interface :active, a2, after a1, 5d\n    section Build\n        Coding :b1, after a2, 8d\n        Release :milestone, after b1, 0d",
                ),
                pick(
                    locale.text("mermaid_tpl_timeline"),
                    "timeline\n    title 版本历程\n    第一季度 : 立项 : 原型\n    第二季度 : 内测\n    第三季度 : 正式发布",
                    "timeline\n    title Release history\n    Q1 : Kickoff : Prototype\n    Q2 : Beta\n    Q3 : Launch",
                ),
                pick(
                    locale.text("mermaid_tpl_mindmap"),
                    "mindmap\n  root((主题))\n    想法\n      要点一\n      要点二\n    资料\n    下一步",
                    "mindmap\n  root((Topic))\n    Ideas\n      First point\n      Second point\n    References\n    Next steps",
                ),
                pick(
                    locale.text("mermaid_tpl_git"),
                    "gitGraph\n    commit id: \"初始化\"\n    branch develop\n    commit id: \"新功能\"\n    checkout main\n    merge develop tag: \"v1.0\"\n    commit id: \"修复\"",
                    "gitGraph\n    commit id: \"init\"\n    branch develop\n    commit id: \"feature\"\n    checkout main\n    merge develop tag: \"v1.0\"\n    commit id: \"fix\"",
                ),
            ],
        ),
        (
            locale.text("mermaid_group_data"),
            vec![
                pick(
                    locale.text("mermaid_tpl_pie"),
                    "pie showData\n    title 时间分配\n    \"写作\" : 50\n    \"阅读\" : 30\n    \"整理\" : 20",
                    "pie showData\n    title Time spent\n    \"Writing\" : 50\n    \"Reading\" : 30\n    \"Organizing\" : 20",
                ),
                pick(
                    locale.text("mermaid_tpl_xy"),
                    "xychart-beta\n    title \"每月字数\"\n    x-axis [\"一月\", \"二月\", \"三月\", \"四月\"]\n    y-axis \"千字\" 0 --> 50\n    bar [12, 28, 35, 42]\n    line [12, 28, 35, 42]",
                    "xychart-beta\n    title \"Words per month\"\n    x-axis [Jan, Feb, Mar, Apr]\n    y-axis \"Thousands\" 0 --> 50\n    bar [12, 28, 35, 42]\n    line [12, 28, 35, 42]",
                ),
                pick(
                    locale.text("mermaid_tpl_quadrant"),
                    "quadrantChart\n    title 事情的轻重缓急\n    x-axis \"不紧急\" --> \"紧急\"\n    y-axis \"不重要\" --> \"重要\"\n    quadrant-1 \"马上做\"\n    quadrant-2 \"安排时间做\"\n    quadrant-3 \"不做\"\n    quadrant-4 \"交给别人\"\n    \"修复故障\": [0.8, 0.85]\n    \"学习\": [0.25, 0.75]",
                    "quadrantChart\n    title Priorities\n    x-axis Not urgent --> Urgent\n    y-axis Not important --> Important\n    quadrant-1 Do now\n    quadrant-2 Schedule\n    quadrant-3 Drop\n    quadrant-4 Delegate\n    Fix outage: [0.8, 0.85]\n    Learning: [0.25, 0.75]",
                ),
            ],
        ),
        (
            locale.text("mermaid_group_software"),
            vec![
                pick(
                    locale.text("mermaid_tpl_class"),
                    "classDiagram\n    class Document {\n        +String title\n        +render()\n    }\n    class Block\n    Document --> Block : 包含",
                    "classDiagram\n    class Document {\n        +String title\n        +render()\n    }\n    class Block\n    Document --> Block",
                ),
                pick(
                    locale.text("mermaid_tpl_er"),
                    "erDiagram\n    USER ||--o{ NOTE : 撰写\n    NOTE ||--|{ TAG : 包含",
                    "erDiagram\n    USER ||--o{ NOTE : writes\n    NOTE ||--|{ TAG : has",
                ),
                pick(
                    locale.text("mermaid_tpl_c4"),
                    "C4Context\n    title 系统上下文\n    Person(user, \"用户\", \"使用系统的人\")\n    System(app, \"应用\", \"主要系统\")\n    System_Ext(mail, \"邮件服务\", \"发送通知\")\n    Rel(user, app, \"使用\")\n    Rel(app, mail, \"发送邮件\", \"SMTP\")",
                    "C4Context\n    title System context\n    Person(user, \"User\", \"Uses the system\")\n    System(app, \"App\", \"Main system\")\n    System_Ext(mail, \"Mail service\", \"Sends notices\")\n    Rel(user, app, \"Uses\")\n    Rel(app, mail, \"Sends mail\", \"SMTP\")",
                ),
            ],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::mermaid_engine::mermaid_svg_for_export;

    #[test]
    fn every_template_renders_in_both_languages() {
        for locale in [Locale::Chinese, Locale::English] {
            let templates: Vec<_> = mermaid_templates(locale).into_iter().flat_map(|(_, group)| group).collect();
            assert_eq!(templates.len(), 14);
            for template in templates {
                assert!(mermaid_svg_for_export(template.source, false).is_some(), "{}", template.label);
            }
        }
    }
}
