//! 设置页「图片」分组：插入图片时的保存位置、PicGo 上传等。

use super::*;

impl MarkdownWorkspace {
    pub(super) fn render_settings_image(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use storage::{ImageInsertAction, ImageUploaderKind};

        let action_label = |act: ImageInsertAction, loc: Locale| match act {
            ImageInsertAction::NoAction => loc.text("settings_img_act_none"),
            ImageInsertAction::CopyToCurrentFolder => loc.text("settings_img_act_current"),
            ImageInsertAction::CopyToAssets => loc.text("settings_img_act_assets"),
            ImageInsertAction::CopyToFilenameAssets => loc.text("settings_img_act_filename_assets"),
            ImageInsertAction::Upload => loc.text("settings_img_act_upload"),
            ImageInsertAction::CopyToCustomPath => loc.text("settings_img_act_custom"),
        };

        // ---- 1. 插入图片时… ----
        let cur_action = self.prefs.image_insert_action;
        let act_key = menu_key("settings-dd-img-action", 0);
        let action_control = self
            .menu_trigger(
                act_key,
                settings_dropdown_trigger(
                    "set-img-action-dropdown",
                    action_label(cur_action, locale),
                    self.app_menu_key() == Some(act_key),
                    pal,
                )
                .min_w(px(228.))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let loc = Self::locale(cx);
                    let cur = this.prefs.image_insert_action;
                    let item = |act: ImageInsertAction| {
                        MenuEntry::item(action_label(act, loc), move |this, _, cx| {
                            if this.prefs.image_insert_action != act {
                                this.prefs.image_insert_action = act;
                                storage::save_prefs(&this.prefs);
                                cx.notify();
                            }
                        })
                        .checked(cur == act)
                    };
                    let entries = vec![
                        item(ImageInsertAction::NoAction),
                        item(ImageInsertAction::CopyToCurrentFolder),
                        item(ImageInsertAction::CopyToAssets),
                        item(ImageInsertAction::CopyToFilenameAssets),
                        item(ImageInsertAction::Upload),
                        item(ImageInsertAction::CopyToCustomPath),
                    ];
                    this.toggle_trigger_menu(act_key, Anchor::TopRight, entries, cx);
                })),
            )
            .into_any_element();

        let mut insert_rows = vec![settings_row(
            locale.text("settings_img_insert_action").to_string(),
            Some(locale.text("settings_img_insert_action_desc").to_string()),
            action_control,
            pal,
        )];

        if cur_action == ImageInsertAction::CopyToCustomPath {
            let custom_ctrl = h_flex()
                .items_center()
                .gap(px(8.))
                .child(div().w(px(240.)).child(Input::new(&self.image_custom_path_input).small()))
                .child(
                    Button::new("set-img-custom-browse")
                        .outline()
                        .small()
                        .compact()
                        .icon(lucide_icon("icons/folder-open.svg"))
                        .tooltip(locale.text("settings_browse_folder"))
                        .on_click(cx.listener(|_this, _, window, cx| {
                            let prompt = Self::locale(cx).text("settings_browse_folder");
                            let dialog = cx.prompt_for_paths(PathPromptOptions {
                                files: false,
                                directories: true,
                                multiple: false,
                                prompt: Some(prompt.into()),
                            });
                            cx.spawn_in(window, async move |this, cx| {
                                let Ok(Ok(Some(paths))) = dialog.await else {
                                    return;
                                };
                                let Some(dir) = paths.into_iter().next() else {
                                    return;
                                };
                                let s = dir.to_string_lossy().into_owned();
                                let _ = this.update_in(cx, |this, window, cx| {
                                    this.prefs.image_custom_path = s.clone();
                                    storage::save_prefs(&this.prefs);
                                    this.with_sync_suppressed(|this| {
                                        this.image_custom_path_input
                                            .update(cx, |st, cx| st.set_value(s, window, cx));
                                    });
                                    cx.notify();
                                });
                            })
                            .detach();
                        })),
                )
                .into_any_element();

            insert_rows.push(settings_row(
                locale.text("settings_img_custom_path").to_string(),
                Some(locale.text("settings_img_custom_path_desc").to_string()),
                custom_ctrl,
                pal,
            ));
        }

        let insert_group = settings_group(
            locale.text("settings_img_group_insert"),
            insert_rows,
            pal,
            card_shadow,
        );

        // ---- 2. 图片语法偏好 ----
        let syntax_group = settings_group(
            locale.text("settings_img_group_syntax"),
            vec![
                settings_row(
                    locale.text("settings_img_prefer_relative").to_string(),
                    Some(locale.text("settings_img_prefer_relative_desc").to_string()),
                    Switch::new("set-img-relative")
                        .small()
                        .checked(self.prefs.image_prefer_relative)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.image_prefer_relative = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_img_dot_slash").to_string(),
                    Some(locale.text("settings_img_dot_slash_desc").to_string()),
                    Switch::new("set-img-dot-slash")
                        .small()
                        .disabled(!self.prefs.image_prefer_relative)
                        .checked(self.prefs.image_prepend_dot_slash)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.image_prepend_dot_slash = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_img_escape_url").to_string(),
                    Some(locale.text("settings_img_escape_url_desc").to_string()),
                    Switch::new("set-img-escape-url")
                        .small()
                        .checked(self.prefs.image_escape_url)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.image_escape_url = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
            ],
            pal,
            card_shadow,
        );

        // ---- 3. 上传服务设定（PicGo app） ----
        let uploader_key = menu_key("settings-dd-img-uploader", 0);
        let uploader_control = self
            .menu_trigger(
                uploader_key,
                settings_dropdown_trigger(
                    "set-img-uploader-dropdown",
                    "PicGo (app)",
                    self.app_menu_key() == Some(uploader_key),
                    pal,
                )
                .min_w(px(180.))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let entries = vec![
                        MenuEntry::item("PicGo (app)", |this, _, cx| {
                            this.prefs.image_uploader = ImageUploaderKind::PicGoApp;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        })
                        .checked(this.prefs.image_uploader == ImageUploaderKind::PicGoApp),
                    ];
                    this.toggle_trigger_menu(uploader_key, Anchor::TopRight, entries, cx);
                })),
            )
            .into_any_element();

        let picgo_path_ctrl = h_flex()
            .items_center()
            .gap(px(8.))
            .child(div().w(px(270.)).child(Input::new(&self.picgo_path_input).small()))
            .child(
                Button::new("set-picgo-browse")
                    .outline()
                    .small()
                    .compact()
                    .icon(lucide_icon("icons/folder-open.svg"))
                    .tooltip(locale.text("settings_picgo_browse"))
                    .on_click(cx.listener(|_this, _, window, cx| {
                        let prompt = Self::locale(cx).text("settings_picgo_browse");
                        let dialog = cx.prompt_for_paths(PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some(prompt.into()),
                        });
                        cx.spawn_in(window, async move |this, cx| {
                            let Ok(Ok(Some(paths))) = dialog.await else {
                                return;
                            };
                            let Some(file) = paths.into_iter().next() else {
                                return;
                            };
                            let s = file.to_string_lossy().into_owned();
                            let _ = this.update_in(cx, |this, window, cx| {
                                this.prefs.picgo_path = s.clone();
                                this.picgo_verify_state = PicGoVerifyState::Idle;
                                storage::save_prefs(&this.prefs);
                                this.with_sync_suppressed(|this| {
                                    this.picgo_path_input
                                        .update(cx, |st, cx| st.set_value(s, window, cx));
                                });
                                cx.notify();
                            });
                        })
                        .detach();
                    })),
            )
            .into_any_element();

        let testing = matches!(self.picgo_verify_state, PicGoVerifyState::Testing);
        let verify_actions = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .px(px(20.))
            .py(px(14.))
            .child(
                action_button("set-picgo-verify")
                    .primary()
                    .disabled(testing)
                    .when(testing, |b| {
                        b.child(
                            gpui_kit::component::spinner::Spinner::new()
                                .icon(lucide_icon("icons/loader-circle.svg"))
                                .with_size(gpui_kit::component::Size::Size(px(14.)))
                                .ease(gpui_kit::linear),
                        )
                    })
                    .label(if testing {
                        locale.text("settings_picgo_verifying")
                    } else {
                        locale.text("settings_picgo_verify")
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        if matches!(this.picgo_verify_state, PicGoVerifyState::Testing) {
                            return;
                        }
                        let path = this.picgo_path_input.read(cx).value().trim().to_string();
                        if this.prefs.picgo_path != path {
                            this.prefs.picgo_path = path.clone();
                            storage::save_prefs(&this.prefs);
                        }
                        this.picgo_verify_state = PicGoVerifyState::Testing;
                        this.picgo_verify_epoch = this.picgo_verify_epoch.wrapping_add(1);
                        let req_epoch = this.picgo_verify_epoch;
                        cx.notify();
                        cx.spawn_in(window, async move |weak, cx| {
                            let outcome = cx
                                .background_spawn(async move {
                                    crate::media::picgo::verify_upload(&path)
                                })
                                .await;
                            let is_success = outcome.is_ok();
                            let mut settled_epoch = 0u64;
                            let _ = weak.update_in(cx, |this, _, cx| {
                                if this.picgo_verify_epoch != req_epoch {
                                    return;
                                }
                                this.picgo_verify_state = match outcome {
                                    Ok(url) => PicGoVerifyState::Success(url),
                                    Err(err) => PicGoVerifyState::Failed(err),
                                };
                                this.picgo_verify_epoch = this.picgo_verify_epoch.wrapping_add(1);
                                settled_epoch = this.picgo_verify_epoch;
                                cx.notify();
                            });
                            // 验证成功提示 8 秒后自动收起，也支持点击右侧 × 或离开当前页立即关闭
                            if is_success && settled_epoch != 0 {
                                cx.background_executor()
                                    .timer(Duration::from_secs(8))
                                    .await;
                                let _ = weak.update(cx, |this, cx| {
                                    if this.picgo_verify_epoch == settled_epoch
                                        && matches!(
                                            this.picgo_verify_state,
                                            PicGoVerifyState::Success(_)
                                        )
                                    {
                                        this.picgo_verify_state = PicGoVerifyState::Idle;
                                        cx.notify();
                                    }
                                });
                            }
                        })
                        .detach();
                    })),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        action_button("set-picgo-download")
                            .outline()
                            .icon(lucide_icon("icons/download.svg"))
                            .label(locale.text("settings_picgo_download"))
                            .on_click(|_, _, cx| {
                                cx.open_url(crate::media::picgo::PICGO_DOWNLOAD_URL);
                            }),
                    )
                    .child(
                        h_flex()
                            .id("set-picgo-docs")
                            .h(px(34.))
                            .px(px(8.))
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_size(px(13.))
                            .text_color(pal.accent)
                            .hover(move |s| s.bg(pal.hover_bg))
                            .on_click(|_, _, cx| {
                                cx.open_url(crate::media::picgo::PICGO_DOCS_URL);
                            })
                            .child(locale.text("settings_picgo_docs"))
                            .child(
                                Icon::default()
                                    .path("icons/external-link.svg")
                                    .size(px(12.5))
                                    .text_color(pal.accent),
                            ),
                    ),
            )
            .into_any_element();

        let mut upload_rows = vec![
            settings_row(
                locale.text("settings_img_uploader").to_string(),
                Some(locale.text("settings_img_uploader_desc").to_string()),
                uploader_control,
                pal,
            ),
            settings_row(
                locale.text("settings_picgo_path").to_string(),
                Some(locale.text("settings_picgo_path_desc").to_string()),
                picgo_path_ctrl,
                pal,
            ),
            verify_actions,
        ];

        let dark = theme::is_dark(cx);
        match &self.picgo_verify_state {
            PicGoVerifyState::Success(url) => {
                let (fg, bg) = AlertKind::Tip.colors(dark);
                let url_s = url.clone();
                upload_rows.push(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap(px(8.))
                        .px(px(20.))
                        .py(px(12.))
                        .bg(bg)
                        .child(
                            Icon::default()
                                .path("icons/check.svg")
                                .size(px(14.))
                                .mt(px(2.))
                                .flex_shrink_0()
                                .text_color(fg),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .child(locale.text("settings_picgo_verify_ok")),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_size(px(12.))
                                        .text_color(pal.text_muted)
                                        .child(url_s),
                                ),
                        )
                        .child(
                            Button::new("set-picgo-verify-ok-dismiss")
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(lucide_icon("icons/x.svg"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_picgo_verify_result();
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                );
            }
            PicGoVerifyState::Failed(err) => {
                let (fg, bg) = AlertKind::Caution.colors(dark);
                let err_s = err.clone();
                upload_rows.push(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap(px(8.))
                        .px(px(20.))
                        .py(px(12.))
                        .bg(bg)
                        .child(
                            Icon::default()
                                .path("icons/octagon-alert.svg")
                                .size(px(14.))
                                .mt(px(2.))
                                .flex_shrink_0()
                                .text_color(fg),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(fg)
                                        .child(locale.text("settings_picgo_verify_fail")),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_size(px(12.))
                                        .text_color(pal.text_muted)
                                        .child(err_s),
                                ),
                        )
                        .child(
                            Button::new("set-picgo-verify-fail-dismiss")
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(lucide_icon("icons/x.svg"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_picgo_verify_result();
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                );
            }
            PicGoVerifyState::Idle | PicGoVerifyState::Testing => {}
        }

        let upload_group = settings_group(
            locale.text("settings_img_group_upload"),
            upload_rows,
            pal,
            card_shadow,
        );

        v_flex()
            .w_full()
            .gap(px(20.))
            .child(insert_group)
            .child(syntax_group)
            .child(upload_group)
            .into_any_element()
    }
}
