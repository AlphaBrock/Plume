//! 保存时的覆盖确认。

use std::path::Path;

use gpui_kit::{AsyncWindowContext, PromptButton, PromptLevel};

use crate::Shell;

/// 系统的保存对话框只问过用户输入的那个名字；补上扩展名后指到别的已有文件时，覆盖前再问一次。
pub async fn may_write_to(path: &Path, asked: &Path, cx: &mut AsyncWindowContext) -> bool {
    if path == asked || !path.exists() {
        return true;
    }
    let Ok(locale) = cx.update(|_, cx| cx.global::<Shell>().locale) else {
        return false;
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let answer = cx.prompt(
        PromptLevel::Warning,
        &locale.format("overwrite_title", "name", &name),
        None,
        // 第一个是默认按钮：误按回车不该覆盖
        &[PromptButton::cancel(locale.text("cancel")), PromptButton::new(locale.text("overwrite_ok"))],
    );
    answer.await == Ok(1)
}
