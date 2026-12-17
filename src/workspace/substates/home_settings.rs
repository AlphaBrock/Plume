//! 主页文档总览与设置中心的页面状态：当前标签、浏览目录、快照、搜索条开合、设置页切换、
//! 版本说明详情页、检查更新与 PicGo 验证结果。
//!
//! 主页搜索框、PicGo 路径框等输入框是 GPUI 实体，留在工作区上；这里只放纯数据，不依赖 GPUI 就能测。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui_kit::{ScrollHandle, point, px};

use crate::storage::home::HomeSnapshot;
use crate::ui::motion::ViewDirection;
use crate::whiteboard::WbError;
use crate::workspace::types::{HomeTab, PicGoVerifyState, SettingsPage, UpdateCheckState};

fn settings_page_order(page: SettingsPage) -> usize {
    match page {
        SettingsPage::General => 0,
        SettingsPage::Editor => 1,
        SettingsPage::Image => 2,
        SettingsPage::Agent => 3,
        SettingsPage::Shortcuts => 4,
        SettingsPage::Storage => 5,
        SettingsPage::About => 6,
    }
}

pub(in crate::workspace) struct HomeSettingsState {
    pub(in crate::workspace) tab: HomeTab,
    pub(in crate::workspace) tab_anim_epoch: u64,
    pub(in crate::workspace) tab_nav_dir: ViewDirection,
    /// 主页「全部文档」当前浏览的目录
    pub(in crate::workspace) browse_dir: Option<PathBuf>,
    pub(in crate::workspace) snapshot: HomeSnapshot,
    /// 主页快照是否已过期（在编辑页保存/新建文件时不立即扫盘，切回主页再刷新）
    pub(in crate::workspace) snapshot_dirty: bool,
    /// 主页后台扫描代数（丢弃迟到的旧快照，避免并发刷新覆盖新结果）
    pub(in crate::workspace) scan_gen: u64,
    pub(in crate::workspace) search_open: bool,
    pub(in crate::workspace) search_anim_epoch: u64,
    pub(in crate::workspace) scroll: ScrollHandle,
    /// 主页里打开着设置中心
    pub(in crate::workspace) settings_open: bool,
    pub(in crate::workspace) settings_page: SettingsPage,
    pub(in crate::workspace) settings_scroll: ScrollHandle,
    pub(in crate::workspace) settings_anim_epoch: u64,
    pub(in crate::workspace) settings_nav_dir: ViewDirection,
    /// 「关于」页里打开着版本说明详情页
    pub(in crate::workspace) release_notes_open: bool,
    /// 版本说明详情页当前选中的版本下标（`None` 表示查看全部版本时间线）
    pub(in crate::workspace) release_notes_selected: Option<usize>,
    pub(in crate::workspace) update_check: UpdateCheckState,
    /// 图像设置页的 PicGo 验证状态与请求版本号（迟到的验证结果凭它丢弃）
    pub(in crate::workspace) picgo_verify_state: PicGoVerifyState,
    pub(in crate::workspace) picgo_verify_epoch: u64,
    /// 白板手写字体（小赖字体）下载状态、进度百分比、取消令牌与最近错误
    pub(in crate::workspace) wb_font_downloading: bool,
    pub(in crate::workspace) wb_font_download_pct: u8,
    pub(in crate::workspace) wb_font_cancel: Option<Arc<AtomicBool>>,
    pub(in crate::workspace) wb_font_error: Option<WbError>,
    pub(in crate::workspace) wb_font_download_failed: bool,
}

impl HomeSettingsState {
    pub(in crate::workspace) fn new(tab: HomeTab, browse_dir: Option<PathBuf>) -> Self {
        Self {
            tab,
            tab_anim_epoch: 1,
            tab_nav_dir: ViewDirection::Up,
            browse_dir,
            snapshot: HomeSnapshot::default(),
            snapshot_dirty: false,
            scan_gen: 0,
            search_open: false,
            search_anim_epoch: 1,
            scroll: ScrollHandle::new(),
            settings_open: false,
            settings_page: SettingsPage::General,
            settings_scroll: ScrollHandle::new(),
            settings_anim_epoch: 1,
            settings_nav_dir: ViewDirection::Up,
            release_notes_open: false,
            release_notes_selected: Some(0),
            update_check: UpdateCheckState::Idle,
            picgo_verify_state: PicGoVerifyState::Idle,
            picgo_verify_epoch: 0,
            wb_font_downloading: false,
            wb_font_download_pct: 0,
            wb_font_cancel: None,
            wb_font_error: None,
            wb_font_download_failed: false,
        }
    }

    /// 切换主页标签；换了标签才重播切换动画（按上下位置决定滑入方向）
    pub(in crate::workspace) fn select_tab(&mut self, target: HomeTab) {
        if self.tab != target {
            self.tab_nav_dir = match target {
                HomeTab::Recent => ViewDirection::Up,
                HomeTab::AllDocs => ViewDirection::Down,
            };
            self.tab_anim_epoch = self.tab_anim_epoch.wrapping_add(1);
        }
        self.tab = target;
    }

    /// 还没有浏览目录、或当前浏览目录已经不在工作区根目录下时，落回工作区根目录
    pub(in crate::workspace) fn ensure_browse_dir(&mut self, folder_root: Option<&PathBuf>) {
        let invalid = match (&self.browse_dir, folder_root) {
            (None, _) => true,
            (Some(browse), Some(root)) => !crate::storage::sidebar::path_within(browse, root),
            (Some(_), None) => false,
        };
        if invalid {
            self.browse_dir = folder_root.cloned();
        }
    }

    /// 聚焦到主页「全部文档」下的指定目录（如右键新建文件夹/文件后立即显示目标目录）
    pub(in crate::workspace) fn focus_dir(&mut self, dir: PathBuf) {
        self.select_tab(HomeTab::AllDocs);
        self.browse_dir = Some(dir);
        self.snapshot_dirty = true;
    }

    /// 启动一次主页后台扫描，清除脏标记并返回本次扫描版本号
    pub(in crate::workspace) fn begin_scan(&mut self) -> u64 {
        self.snapshot_dirty = false;
        self.scan_gen = self.scan_gen.wrapping_add(1);
        self.scan_gen
    }

    /// 仅当后台扫描结果仍是最新的那一次时采纳快照
    pub(in crate::workspace) fn accept_scan(&mut self, scan_gen: u64, snapshot: HomeSnapshot) -> bool {
        if self.scan_gen != scan_gen {
            return false;
        }
        self.snapshot = snapshot;
        true
    }

    /// 打开主页搜索条；从关到开时重播入场动画
    pub(in crate::workspace) fn open_search(&mut self) {
        if !self.search_open {
            self.search_anim_epoch = self.search_anim_epoch.wrapping_add(1);
        }
        self.search_open = true;
    }

    /// 清除 PicGo 验证已结束的结果条（验证进行中时不打断）
    pub(in crate::workspace) fn clear_picgo_verify_result(&mut self) {
        if !matches!(self.picgo_verify_state, PicGoVerifyState::Testing) {
            self.picgo_verify_state = PicGoVerifyState::Idle;
            self.picgo_verify_epoch = self.picgo_verify_epoch.wrapping_add(1);
        }
    }

    pub(in crate::workspace) fn picgo_verifying(&self) -> bool {
        matches!(self.picgo_verify_state, PicGoVerifyState::Testing)
    }

    /// 开始一次 PicGo 验证，返回这次请求的版本号
    pub(in crate::workspace) fn begin_picgo_verify(&mut self) -> u64 {
        self.picgo_verify_state = PicGoVerifyState::Testing;
        self.picgo_verify_epoch = self.picgo_verify_epoch.wrapping_add(1);
        self.picgo_verify_epoch
    }

    /// 验证结果回来：请求已过期（版本号对不上）就丢弃并返回 `None`，
    /// 否则记下结果并返回结果条的新版本号（成功提示到点自动收起时凭它判断）
    pub(in crate::workspace) fn settle_picgo_verify(
        &mut self,
        req_epoch: u64,
        outcome: Result<String, String>,
    ) -> Option<u64> {
        if self.picgo_verify_epoch != req_epoch {
            return None;
        }
        self.picgo_verify_state = match outcome {
            Ok(url) => PicGoVerifyState::Success(url),
            Err(err) => PicGoVerifyState::Failed(err),
        };
        self.picgo_verify_epoch = self.picgo_verify_epoch.wrapping_add(1);
        Some(self.picgo_verify_epoch)
    }

    /// 成功提示到点：仍是那一次的成功结果才收起，返回是否收起了
    pub(in crate::workspace) fn expire_picgo_success(&mut self, settled_epoch: u64) -> bool {
        if self.picgo_verify_epoch == settled_epoch
            && matches!(self.picgo_verify_state, PicGoVerifyState::Success(_))
        {
            self.picgo_verify_state = PicGoVerifyState::Idle;
            true
        } else {
            false
        }
    }

    /// 切到设置中心的某一页（也从版本说明详情页退回）。离开图像页时清掉 PicGo 结果条。
    /// 已经在这一页且不在详情页时什么都不做，返回 `false`
    pub(in crate::workspace) fn switch_settings_page(&mut self, target: SettingsPage) -> bool {
        if self.settings_page == target && !self.release_notes_open {
            return false;
        }
        if self.settings_page == SettingsPage::Image && target != SettingsPage::Image {
            self.clear_picgo_verify_result();
        }
        self.settings_nav_dir = if self.release_notes_open && self.settings_page == target {
            ViewDirection::Right
        } else if settings_page_order(target) >= settings_page_order(self.settings_page) {
            ViewDirection::Up
        } else {
            ViewDirection::Down
        };
        self.settings_page = target;
        self.release_notes_open = false;
        self.settings_anim_epoch = self.settings_anim_epoch.wrapping_add(1);
        true
    }

    /// 打开设置中心（已打开时不动）
    pub(in crate::workspace) fn ensure_settings_open(&mut self) {
        if !self.settings_open {
            self.settings_open = true;
            self.release_notes_open = false;
            self.settings_nav_dir = ViewDirection::Left;
            self.settings_anim_epoch = self.settings_anim_epoch.wrapping_add(1);
        }
    }

    /// 离开主页：收起设置中心和详情页，清掉 PicGo 结果条
    pub(in crate::workspace) fn leave_home(&mut self) {
        self.settings_open = false;
        self.release_notes_open = false;
        self.clear_picgo_verify_result();
    }

    /// 关闭设置中心回到文档总览；本来就没开时返回 `false`
    pub(in crate::workspace) fn close_settings(&mut self) -> bool {
        if !self.settings_open {
            return false;
        }
        self.leave_home();
        self.tab_nav_dir = ViewDirection::Right;
        self.tab_anim_epoch = self.tab_anim_epoch.wrapping_add(1);
        true
    }

    /// 打开版本说明详情页（默认选中最新版本），滚回顶部
    pub(in crate::workspace) fn open_release_notes(&mut self) {
        self.release_notes_open = true;
        self.release_notes_selected = Some(0);
        self.settings_nav_dir = ViewDirection::Left;
        self.settings_anim_epoch = self.settings_anim_epoch.wrapping_add(1);
        self.reset_settings_scroll();
    }

    /// 从版本说明详情页退回「关于」页，滚回顶部
    pub(in crate::workspace) fn close_release_notes(&mut self) {
        self.release_notes_open = false;
        self.settings_nav_dir = ViewDirection::Right;
        self.settings_anim_epoch = self.settings_anim_epoch.wrapping_add(1);
        self.reset_settings_scroll();
    }

    pub(in crate::workspace) fn reset_settings_scroll(&self) {
        self.settings_scroll.set_offset(point(px(0.), px(0.)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> HomeSettingsState {
        HomeSettingsState::new(HomeTab::AllDocs, None)
    }

    #[test]
    fn select_tab_and_search_bump_epochs_only_on_change() {
        let mut h = state();
        h.select_tab(HomeTab::AllDocs);
        assert_eq!(h.tab_anim_epoch, 1);
        h.select_tab(HomeTab::Recent);
        assert!(h.tab == HomeTab::Recent);
        assert_eq!(h.tab_anim_epoch, 2);
        h.open_search();
        h.open_search();
        assert!(h.search_open);
        assert_eq!(h.search_anim_epoch, 2);
    }

    #[test]
    fn ensure_browse_dir_preserves_in_root_sub_and_resets_out_of_root() {
        let mut h = state();
        let root = PathBuf::from("root");
        h.ensure_browse_dir(Some(&root));
        assert_eq!(h.browse_dir.as_ref(), Some(&root));
        // 工作区内的子目录保留
        let sub = root.join("sub");
        h.browse_dir = Some(sub.clone());
        h.ensure_browse_dir(Some(&root));
        assert_eq!(h.browse_dir, Some(sub));
        // 切换工作区后旧工作区路径必须回退到新工作区根目录
        let other = PathBuf::from("other_ws");
        h.browse_dir = Some(other);
        h.ensure_browse_dir(Some(&root));
        assert_eq!(h.browse_dir, Some(root));
    }

    #[test]
    fn focus_dir_and_scan_gen_drop_stale_snapshots() {
        let mut h = state();
        h.select_tab(HomeTab::Recent);
        h.focus_dir(PathBuf::from("ws/sub"));
        assert!(h.tab == HomeTab::AllDocs);
        assert_eq!(h.browse_dir, Some(PathBuf::from("ws/sub")));
        assert!(h.snapshot_dirty);

        let g1 = h.begin_scan();
        assert!(!h.snapshot_dirty);
        let g2 = h.begin_scan();
        assert!(!h.accept_scan(g1, HomeSnapshot::default()), "stale scan must be ignored");
        let mut fresh = HomeSnapshot::default();
        fresh.folders.push(crate::storage::home::HomeFolderItem {
            path: PathBuf::from("ws/sub/new_dir"),
            name: "new_dir".into(),
            doc_count: 0,
        });
        assert!(h.accept_scan(g2, fresh));
        assert_eq!(h.snapshot.folders.len(), 1);
        assert_eq!(h.snapshot.folders[0].name, "new_dir");
    }

    #[test]
    fn switching_pages_clears_picgo_result_when_leaving_image() {
        let mut h = state();
        assert!(!h.switch_settings_page(SettingsPage::General), "已在本页");
        assert!(h.switch_settings_page(SettingsPage::Image));
        let epoch = h.begin_picgo_verify();
        h.settle_picgo_verify(epoch, Err("boom".into())).unwrap();
        assert!(h.switch_settings_page(SettingsPage::About));
        assert_eq!(h.picgo_verify_state, PicGoVerifyState::Idle);

        h.open_release_notes();
        assert!(h.release_notes_open);
        assert!(h.switch_settings_page(SettingsPage::About), "从详情页退回同一页也算切换");
        assert!(!h.release_notes_open);
    }

    #[test]
    fn picgo_verify_drops_stale_results_and_keeps_testing() {
        let mut h = state();
        let stale = h.begin_picgo_verify();
        assert!(h.picgo_verifying());
        h.clear_picgo_verify_result();
        assert!(h.picgo_verifying(), "验证进行中不打断");
        assert_eq!(h.settle_picgo_verify(stale - 1, Ok("u".into())), None);
        let settled = h.settle_picgo_verify(stale, Ok("u".into())).unwrap();
        assert_eq!(h.picgo_verify_state, PicGoVerifyState::Success("u".into()));
        assert!(!h.expire_picgo_success(settled - 1));
        assert!(h.expire_picgo_success(settled));
        assert_eq!(h.picgo_verify_state, PicGoVerifyState::Idle);
    }

    #[test]
    fn settings_open_close_cycle() {
        let mut h = state();
        assert!(!h.close_settings());
        h.ensure_settings_open();
        h.ensure_settings_open();
        assert_eq!(h.settings_anim_epoch, 2);
        h.release_notes_open = true;
        assert!(h.close_settings());
        assert!(!h.settings_open && !h.release_notes_open);
        assert_eq!(h.tab_anim_epoch, 2);

        h.open_release_notes();
        h.release_notes_selected = None;
        h.close_release_notes();
        assert!(!h.release_notes_open);
        h.open_release_notes();
        assert_eq!(h.release_notes_selected, Some(0));
    }
}
