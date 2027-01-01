//! 主页文档总览与设置中心的页面状态：当前标签、浏览目录、快照、搜索结果、设置页切换、
//! 版本说明详情页、检查更新与 PicGo 验证结果。
//!
//! 主页搜索框、PicGo 路径框等输入框是 GPUI 实体，留在工作区上；这里只放纯数据，不依赖 GPUI 就能测。

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use gpui_kit::{ScrollHandle, UniformListScrollHandle, point, px};

use crate::storage::home::{HomeDocItem, HomeSnapshot};
use crate::storage::sidebar::path_within;
use crate::ui::motion::ViewDirection;
use crate::whiteboard::WbError;
use crate::workspace::home_view::morph::ViewMorph;
use crate::workspace::substates::ReleaseNotesState;
use crate::workspace::types::{HomeTab, PicGoVerifyState, SettingsPage, UpdateCheckState};

fn settings_page_order(page: SettingsPage) -> usize {
    match page {
        SettingsPage::General => 0,
        SettingsPage::Editor => 1,
        SettingsPage::Image => 2,
        SettingsPage::Agent => 3,
        SettingsPage::Voice => 4,
        SettingsPage::Shortcuts => 5,
        SettingsPage::Storage => 6,
        SettingsPage::About => 7,
    }
}

struct PendingDir {
    /// 新内容从哪边滑进来，`None` 时直接换
    slide: Option<ViewDirection>,
    select: Option<PathBuf>,
}

/// 主页搜索框的后台搜索：整个工作区的标题、文件名和开头几行
#[derive(Default)]
pub(in crate::workspace) struct HomeSearch {
    /// 最新一次输入的编号，晚到的旧结果凭它丢弃
    seq: Arc<AtomicU64>,
    /// `docs` 回答的是哪个词
    query: String,
    docs: Vec<HomeDocItem>,
}

impl HomeSearch {
    /// 输入变了：返回这次搜索的编号。清空时顺带放掉上次的结果
    pub(in crate::workspace) fn begin(&mut self, query: &str) -> u64 {
        if query.is_empty() {
            self.query.clear();
            self.docs = Vec::new();
        }
        self.seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// 给后台线程用：这次搜索是不是已经被新的输入取代
    pub(in crate::workspace) fn cancel_check(&self, seq: u64) -> impl Fn() -> bool + Send + 'static {
        let latest = self.seq.clone();
        move || latest.load(Ordering::Relaxed) != seq
    }

    pub(in crate::workspace) fn accept(&mut self, seq: u64, query: String, docs: Vec<HomeDocItem>) -> bool {
        if self.seq.load(Ordering::Relaxed) != seq {
            return false;
        }
        self.query = query;
        self.docs = docs;
        true
    }

    /// 上一次搜到的文档；`query` 还没搜完时由调用方再筛一遍
    pub(in crate::workspace) fn docs(&self) -> &[HomeDocItem] {
        &self.docs
    }

    pub(in crate::workspace) fn answers(&self, query: &str) -> bool {
        self.query == query
    }
}

pub(in crate::workspace) struct HomeSettingsState {
    /// 正在显示的页面；要高亮哪个入口用 `nav_tab`
    pub(in crate::workspace) tab: HomeTab,
    pub(in crate::workspace) tab_anim_epoch: u64,
    pub(in crate::workspace) tab_nav_dir: ViewDirection,
    /// 主页「文件库」当前浏览的目录
    pub(in crate::workspace) browse_dir: Option<PathBuf>,
    pub(in crate::workspace) snapshot: HomeSnapshot,
    /// 主页快照是否已过期（在编辑页保存/新建文件时不立即扫盘，切回主页再刷新）
    pub(in crate::workspace) snapshot_dirty: bool,
    /// 已经扫描过至少一次：之前不显示“没有文档”
    pub(in crate::workspace) loaded: bool,
    /// 主页后台扫描代数（丢弃迟到的旧快照，避免并发刷新覆盖新结果）
    pub(in crate::workspace) scan_gen: u64,
    /// 已经要求打开、还在扫描的目录：扫完才换内容，旧内容不会先滑进来一次
    pending_dir: Option<PendingDir>,
    pub(in crate::workspace) scroll: ScrollHandle,
    /// 列表和宫格切换的过渡；换了一批内容就作废
    pub(in crate::workspace) view_morph: Cell<Option<ViewMorph>>,
    /// 方向键选中的文件夹或文档
    pub(in crate::workspace) selected: Option<PathBuf>,
    /// 左栏文件夹树里展开的文件夹
    pub(in crate::workspace) expanded: HashSet<PathBuf>,
    /// 当前工作区在左栏里收起了文件夹树
    pub(in crate::workspace) tree_collapsed: bool,
    pub(in crate::workspace) nav_scroll: UniformListScrollHandle,
    pub(in crate::workspace) search: HomeSearch,
    /// 主页里打开着设置中心
    pub(in crate::workspace) settings_open: bool,
    pub(in crate::workspace) settings_page: SettingsPage,
    pub(in crate::workspace) settings_scroll: ScrollHandle,
    pub(in crate::workspace) settings_anim_epoch: u64,
    pub(in crate::workspace) settings_nav_dir: ViewDirection,
    /// 「关于」页里打开着版本说明详情页
    pub(in crate::workspace) release_notes_open: bool,
    /// 版本说明详情页里展开了什么、选中了哪一行
    pub(in crate::workspace) release_notes: ReleaseNotesState,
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
            loaded: false,
            scan_gen: 0,
            pending_dir: None,
            scroll: ScrollHandle::new(),
            view_morph: Cell::new(None),
            selected: None,
            expanded: HashSet::new(),
            tree_collapsed: false,
            nav_scroll: UniformListScrollHandle::new(),
            search: HomeSearch::default(),
            settings_open: false,
            settings_page: SettingsPage::General,
            settings_scroll: ScrollHandle::new(),
            settings_anim_epoch: 1,
            settings_nav_dir: ViewDirection::Up,
            release_notes_open: false,
            release_notes: ReleaseNotesState::default(),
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
        self.pending_dir = None;
        if self.tab != target {
            self.tab_nav_dir = match target {
                HomeTab::Recent => ViewDirection::Down,
                HomeTab::AllDocs => ViewDirection::Up,
            };
            self.tab_anim_epoch = self.tab_anim_epoch.wrapping_add(1);
            self.content_replaced();
        }
        self.tab = target;
    }

    /// 左栏高亮哪个入口：点了文件夹、内容还没扫完时已经算在文件库
    pub(in crate::workspace) fn nav_tab(&self) -> HomeTab {
        if self.pending_dir.is_some() { HomeTab::AllDocs } else { self.tab }
    }

    /// 打开文件库里的一个目录，调用后要接着扫描。扫描结果到了才换内容（见 `accept_scan`）；
    /// 键盘操作不播放动画
    pub(in crate::workspace) fn go_to_dir(&mut self, dir: PathBuf, animate: bool) {
        let going_up = self.shown_dir().is_some_and(|shown| shown != dir && path_within(shown, &dir));
        for parent in dir.ancestors().skip(1) {
            self.expanded.insert(parent.to_path_buf());
        }
        // 键盘回上级时停在刚才那个文件夹上，再按回车就能回去
        let select = (going_up && !animate)
            .then(|| self.shown_dir()?.ancestors().find(|a| a.parent() == Some(&dir)).map(Path::to_path_buf))
            .flatten();
        self.browse_dir = Some(dir);
        self.pending_dir = Some(PendingDir {
            slide: animate.then_some(if going_up { ViewDirection::Right } else { ViewDirection::Left }),
            select,
        });
    }

    /// 正在显示的目录（快照扫的那个；还没有快照时是要扫的那个）
    pub(in crate::workspace) fn shown_dir(&self) -> Option<&Path> {
        self.snapshot.dir.as_deref().or(self.browse_dir.as_deref())
    }

    /// 换了一批内容：回到顶部，取消选中
    pub(in crate::workspace) fn content_replaced(&mut self) {
        self.selected = None;
        self.view_morph.set(None);
        self.scroll.set_offset(point(px(0.), px(0.)));
    }

    /// 画主页的每一帧开头调用一次，返回列表和宫格的过渡还在不在动
    pub(in crate::workspace) fn tick_view_morph(&self) -> bool {
        let Some(mut morph) = self.view_morph.get() else {
            return false;
        };
        let moving = morph.tick();
        self.view_morph.set(Some(morph));
        moving
    }

    /// 正在进行的过渡，停稳了就没有
    pub(in crate::workspace) fn moving_view_morph(&self) -> Option<ViewMorph> {
        self.view_morph.get().filter(ViewMorph::is_moving)
    }

    /// 还没有浏览目录、或当前浏览目录已经不在工作区根目录下时，落回工作区根目录
    pub(in crate::workspace) fn ensure_browse_dir(&mut self, folder_root: Option<&PathBuf>) {
        let invalid = match (&self.browse_dir, folder_root) {
            (None, _) => true,
            (Some(browse), Some(root)) => !path_within(browse, root),
            (Some(_), None) => false,
        };
        if invalid {
            self.browse_dir = folder_root.cloned();
        }
    }

    /// 聚焦到主页「文件库」下的指定目录（如右键新建文件夹/文件后立即显示目标目录）
    pub(in crate::workspace) fn focus_dir(&mut self, dir: PathBuf) {
        self.go_to_dir(dir, true);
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
        let changed = self.snapshot.dir != snapshot.dir;
        let regrouped = self.snapshot.subfolders != snapshot.subfolders;
        self.snapshot = snapshot;
        self.loaded = true;
        if let Some(pending) = self.pending_dir.take()
            && (changed || self.tab != HomeTab::AllDocs)
        {
            self.tab = HomeTab::AllDocs;
            if let Some(dir) = pending.slide {
                self.tab_nav_dir = dir;
                self.tab_anim_epoch = self.tab_anim_epoch.wrapping_add(1);
            }
            self.content_replaced();
            self.selected = pending.select;
        } else if regrouped && self.tab == HomeTab::AllDocs {
            self.content_replaced();
        }
        true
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

    /// 打开版本说明详情页（默认展开最新版本），滚回顶部
    pub(in crate::workspace) fn open_release_notes(&mut self) {
        self.release_notes_open = true;
        self.release_notes.reset();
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
    use crate::workspace::substates::NotesRow;

    fn state() -> HomeSettingsState {
        HomeSettingsState::new(HomeTab::AllDocs, None)
    }

    #[test]
    fn select_tab_bumps_the_epoch_only_on_change() {
        let mut h = state();
        h.select_tab(HomeTab::AllDocs);
        assert_eq!(h.tab_anim_epoch, 1);
        h.select_tab(HomeTab::Recent);
        assert!(h.tab == HomeTab::Recent);
        assert_eq!(h.tab_anim_epoch, 2);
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
        assert!(h.nav_tab() == HomeTab::AllDocs);
        assert!(h.tab == HomeTab::Recent, "扫完之前还显示原来的内容");
        assert_eq!(h.browse_dir, Some(PathBuf::from("ws/sub")));
        assert!(h.snapshot_dirty);

        let g1 = h.begin_scan();
        assert!(!h.snapshot_dirty);
        let g2 = h.begin_scan();
        assert!(!h.accept_scan(g1, HomeSnapshot::default()), "stale scan must be ignored");
        let mut fresh = HomeSnapshot { dir: h.browse_dir.clone(), ..Default::default() };
        fresh.folders.push(crate::storage::home::HomeFolderItem {
            path: PathBuf::from("ws/sub/new_dir"),
            name: "new_dir".into(),
            doc_count: 0,
            depth: 1,
            has_children: false,
        });
        assert!(h.accept_scan(g2, fresh));
        assert!(h.tab == HomeTab::AllDocs);
        assert_eq!(h.snapshot.folders.len(), 1);
        assert_eq!(h.snapshot.folders[0].name, "new_dir");
    }

    #[test]
    fn opening_a_dir_animates_once_when_its_content_arrives() {
        fn scan(h: &mut HomeSettingsState) {
            let seq = h.begin_scan();
            let snapshot = HomeSnapshot { dir: h.browse_dir.clone(), ..Default::default() };
            assert!(h.accept_scan(seq, snapshot));
        }
        let mut h = state();
        h.go_to_dir(PathBuf::from("ws"), true);
        scan(&mut h);
        let epoch = h.tab_anim_epoch;

        h.go_to_dir(PathBuf::from("ws/a/b"), true);
        assert_eq!(h.tab_anim_epoch, epoch, "内容没到不播放");
        assert!(h.expanded.contains(Path::new("ws/a")), "左栏展开到这个文件夹");
        scan(&mut h);
        assert_eq!(h.tab_anim_epoch, epoch + 1);
        // 文件有变动时重新扫描同一个目录：不播放，也不取消选中
        h.selected = Some(PathBuf::from("ws/a/b/x.md"));
        scan(&mut h);
        assert_eq!(h.tab_anim_epoch, epoch + 1);
        assert!(h.selected.is_some());
        // 打开“包含子文件夹”：换了一批内容，取消选中，不播放
        let seq = h.begin_scan();
        let all = HomeSnapshot { dir: h.browse_dir.clone(), subfolders: true, ..Default::default() };
        assert!(h.accept_scan(seq, all));
        assert_eq!((h.tab_anim_epoch, h.selected.is_none()), (epoch + 1, true));
        // 键盘回上级：不播放，停在刚才的文件夹上
        h.go_to_dir(PathBuf::from("ws/a"), false);
        scan(&mut h);
        assert_eq!(h.tab_anim_epoch, epoch + 1);
        assert_eq!(h.selected.as_deref(), Some(Path::new("ws/a/b")));
    }

    #[test]
    fn late_search_results_are_dropped() {
        let mut s = HomeSearch::default();
        let first = s.begin("a");
        let first_cancelled = s.cancel_check(first);
        assert!(!first_cancelled());
        let second = s.begin("ab");
        assert!(first_cancelled());
        assert!(!s.accept(first, "a".into(), Vec::new()));
        assert!(s.accept(second, "ab".into(), Vec::new()));
        assert!(s.answers("ab"));
        s.begin("");
        assert!(!s.answers("ab"));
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
        h.release_notes.click(NotesRow::Release(0));
        assert!(!h.release_notes.is_expanded(0));
        h.close_release_notes();
        assert!(!h.release_notes_open);
        h.open_release_notes();
        assert!(h.release_notes.is_expanded(0));
    }
}
