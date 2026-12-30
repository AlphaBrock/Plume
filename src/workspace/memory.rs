//! 空闲时的内存回收：滚动停下、窗口失焦或最小化之后，按条件释放图片纹理、缓存和进程堆。

use crate::workspace::substates::{
    ANIMATION_DEFER_RETRY, MAX_ANIMATION_RETRIES, OVERGROWN_GLYPH_ATLAS_BYTES, ReclaimTier,
};
use crate::workspace::types::EditorViewMode;

use std::time::Instant;

use gpui_kit::{Context, Window};

use crate::media::image_cache;
use crate::platform;

use super::MarkdownWorkspace;

impl MarkdownWorkspace {
    /// 渲染入口 O(1) 观测视图过渡动画版本号与滚动偏移，零分配维护动画保护宽限期与滚停静默回收。
    pub(super) fn observe_render_memory_signals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        let sig = (
            self.view_anim_epoch,
            self.editor_view_anim_epoch,
            self.sidebar_tab_anim_epoch,
            self.home.tab_anim_epoch,
            self.home.settings_anim_epoch,
        );
        self.memory.observe_anim_epochs(sig, now);

        if !self.show_home && self.mode == EditorViewMode::Wysiwyg {
            let scroll_y = f32::from(self.scroll_handle.offset().y);
            if let Some(epoch) = self.memory.observe_scroll_y(scroll_y, now) {
                self.spawn_post_scroll_reclaim(epoch, window, cx);
            }
        }
    }

    /// 单实例合并的滚停静默回收器：整个连续滚动会话只派生 1 个异步任务，滚停 600ms 且无动画后执行轻量回收。
    fn spawn_post_scroll_reclaim(&self, epoch: u64, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |weak, cx| {
            let mut wait = ReclaimTier::PostScroll.default_delay();
            let mut anim_retries = 0u8;
            loop {
                cx.background_executor().timer(wait).await;
                let next_wait = weak.update_in(cx, |ws, window, cx| {
                    if !ws.memory.is_current(ReclaimTier::PostScroll, epoch) {
                        return None;
                    }
                    if ws.show_home || ws.mode != EditorViewMode::Wysiwyg {
                        ws.memory.scroll_timer_running = false;
                        return None;
                    }
                    let delay = ReclaimTier::PostScroll.default_delay();
                    if let Some(last) = ws.memory.last_scroll_at {
                        let elapsed = last.elapsed();
                        if elapsed < delay {
                            return Some(delay - elapsed);
                        }
                    }
                    if ws.has_active_animations() && anim_retries < MAX_ANIMATION_RETRIES {
                        anim_retries += 1;
                        return Some(ANIMATION_DEFER_RETRY);
                    }
                    ws.memory.scroll_timer_running = false;
                    ws.execute_memory_reclaim(ReclaimTier::PostScroll, window, cx);
                    None
                });
                match next_wait {
                    Ok(Some(d)) => wait = d,
                    _ => break,
                }
            }
        })
        .detach();
    }

    /// 调度一档动画安全的静默窗口内存回收任务（同通道新请求自动作废旧任务；唤醒时若动画未结束则顺延让路）。
    pub(in crate::workspace) fn schedule_memory_reclaim(
        &mut self,
        tier: ReclaimTier,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let epoch = self.memory.arm(tier);
        let initial_delay = tier.default_delay();
        cx.spawn_in(window, async move |weak, cx| {
            let mut wait = initial_delay;
            let mut anim_retries = 0u8;
            loop {
                cx.background_executor().timer(wait).await;
                let next_wait = weak.update_in(cx, |ws, window, cx| {
                    if !ws.memory.is_current(tier, epoch) {
                        return None;
                    }
                    // 窗口最小化时请求帧已暂停，不必等动画；其余档位严格避开任何活跃动画，确保 120fps+
                    if tier != ReclaimTier::WindowMinimize
                        && ws.has_active_animations()
                        && anim_retries < MAX_ANIMATION_RETRIES
                    {
                        anim_retries += 1;
                        return Some(ANIMATION_DEFER_RETRY);
                    }
                    ws.execute_memory_reclaim(tier, window, cx);
                    None
                });
                match next_wait {
                    Ok(Some(d)) => wait = d,
                    _ => break,
                }
            }
        })
        .detach();
    }

    fn execute_memory_reclaim(
        &mut self,
        tier: ReclaimTier,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match tier {
            ReclaimTier::PostScroll => {
                if self.show_home || self.mode != EditorViewMode::Wysiwyg {
                    return;
                }
                let released = image_cache::release_offscreen_gpu_textures_now();
                image_cache::drain_dropped_images(window);
                #[cfg(windows)]
                {
                    if released > 0 {
                        platform::trim_window_gpu_memory(window, None, false, false);
                    }
                    platform::collect_allocator_light();
                }
                let _ = released;
            }
            ReclaimTier::PostTabClose => {
                image_cache::drain_dropped_images(window);
                self.clear_unused_source_editor(window, cx);
                #[cfg(windows)]
                {
                    let shrink_buffers = self.show_home || self.tabs.len() <= 2;
                    platform::trim_window_gpu_memory(
                        window,
                        Some(OVERGROWN_GLYPH_ATLAS_BYTES),
                        shrink_buffers,
                        false,
                    );
                    platform::compact_process_heap();
                }
            }
            ReclaimTier::PostTabSwitch => {
                if self.show_home {
                    return;
                }
                self.reclaim_closed_doc_media(false, window);
                self.clear_unused_source_editor(window, cx);
                #[cfg(windows)]
                {
                    platform::trim_window_gpu_memory(
                        window,
                        Some(OVERGROWN_GLYPH_ATLAS_BYTES),
                        true,
                        false,
                    );
                    platform::compact_process_heap();
                }
            }
            ReclaimTier::HomeIdle => {
                if !self.show_home || self.memory.home_idle_trimmed {
                    return;
                }
                self.hibernate_all_clean_bg_tabs();
                self.doc.release_inline_views(|_| false);
                self.reclaim_closed_doc_media(true, window);
                self.clear_unused_source_editor(window, cx);
                self.unload_asr_if_idle();
                self.unload_meeting_asr_if_idle();
                #[cfg(windows)]
                {
                    // 不置 force_render_pending（膨胀字形页已在 PostTabClose 收敛为紧凑单页），
                    // 避免立刻唤醒 VSync 重绘把刚释放的 16.6MB 深度缓冲与工作集拉回。
                    platform::trim_window_gpu_memory(window, None, true, true);
                    platform::compact_process_heap();
                    if self.has_only_empty_untitled_tab() {
                        platform::trim_process_working_set();
                    }
                }
                self.memory.home_idle_trimmed = true;
            }
            ReclaimTier::WindowBlur => {
                if window.is_window_active() || self.memory.blur_trimmed {
                    return;
                }
                image_cache::release_all_gpu_textures();
                image_cache::drain_dropped_images(window);
                self.hibernate_all_clean_bg_tabs();
                self.release_offscreen_inline_views();
                crate::markdown::highlight::release_engine();
                self.clear_unused_source_editor(window, cx);
                self.unload_asr_if_idle();
                self.unload_meeting_asr_if_idle();
                #[cfg(windows)]
                {
                    platform::trim_window_gpu_memory(window, None, true, true);
                    platform::compact_process_heap();
                    platform::trim_process_working_set();
                }
                self.memory.blur_trimmed = true;
            }
            ReclaimTier::WindowMinimize => {
                if self.memory.window_visible || self.memory.minimize_suspended {
                    return;
                }
                self.hibernate_all_clean_bg_tabs();
                self.doc.release_inline_views(|_| false);
                self.reclaim_closed_doc_media(true, window);
                self.clear_unused_source_editor(window, cx);
                self.unload_asr_if_idle();
                self.unload_meeting_asr_if_idle();
                #[cfg(windows)]
                {
                    platform::suspend_window_gpu_for_minimize(window);
                    platform::compact_process_heap();
                    platform::trim_process_working_set();
                }
                self.memory.minimize_suspended = true;
            }
        }
    }
}
