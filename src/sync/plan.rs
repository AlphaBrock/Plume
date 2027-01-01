//! 比较本机、云端和上次同步的记录，决定每个文件怎么办。纯计算，不读写任何东西。
//!
//! 原则：只有一边变了就跟着变的那边；两边都变了就是冲突，两份都留；
//! 一边删了、一边改了，留改过的；没有记录（第一次同步）时从不删除。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::baseline::BaseEntry;
use super::conflicts;
use super::remote::{RemoteFile, RemoteVersion};
use super::scan::{LocalFile, Stamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// 传到云端
    Upload,
    /// 取到本机
    Download,
    /// 别的电脑删了：本机的移到回收站
    DeleteLocal,
    /// 本机删了：删掉云端的
    DeleteRemote,
    /// 两边都变了。执行时先取下来比内容，一样就只更新记录
    Conflict,
    /// 内容没变，只更新记录（修改时间变了，或者两边一样）
    Record,
    /// 两边都没有了，去掉记录
    Forget,
}

impl Action {
    /// 要不要列给用户看
    pub fn is_visible(self) -> bool {
        !matches!(self, Self::Record | Self::Forget)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// 见 `scan::key`
    pub key: String,
    /// 本机的写法；本机没有时和云端的一样
    pub path: String,
    /// 云端的写法；云端没有时和本机的一样
    pub remote_path: String,
    pub action: Action,
    /// 计划时本机文件的样子；执行之前再对一遍
    pub local: Option<Stamp>,
    /// 计划时云端的版本
    pub remote: Option<RemoteVersion>,
    /// 本机的内容哈希，算过才有
    pub hash: Option<String>,
}

/// 本机的文件，和它相对上次同步有没有变
#[derive(Clone, Debug)]
pub struct Local {
    pub file: LocalFile,
    /// 大小或修改时间和记录不同时才算
    pub hash: Option<String>,
}

pub struct Sides<'a> {
    pub local: &'a BTreeMap<String, Local>,
    pub remote: &'a BTreeMap<String, RemoteFile>,
    pub base: &'a BTreeMap<String, BaseEntry>,
    /// 这次不碰的文件
    pub skip: &'a HashSet<String>,
    /// 没有记录、两边都有的文件里，已经确认内容一样的
    pub identical: &'a HashSet<String>,
}

pub fn plan(sides: &Sides<'_>) -> Vec<Item> {
    let mut items = plan_each(sides);
    keep_resolved(&mut items);
    items
}

/// 冲突副本是哪个文件的（都是 `scan::key` 的写法）；不是冲突副本返回 `None`
pub fn original_key(key: &str) -> Option<String> {
    let at = key.rfind('/').map_or(0, |i| i + 1);
    conflicts::parse_copy_name(&key[at..]).map(|(name, _)| format!("{}{name}", &key[..at]))
}

/// 处理完冲突后副本会被删掉，因为内容已经并进原文件，所以原文件要当成刚改过的：
/// 哪怕它正好和上次同步时一样，也不能跟着别的电脑删掉或换掉，不然两份都没了
fn keep_resolved(items: &mut [Item]) {
    let copies: HashMap<String, Action> = items.iter().filter_map(|i| Some((original_key(&i.key)?, i.action))).collect();
    for item in items {
        item.action = match (copies.get(&item.key), item.action) {
            // 副本在这边处理，原文件在别处删了或改了
            (Some(Action::DeleteRemote), Action::DeleteLocal) => Action::Upload,
            (Some(Action::DeleteRemote), Action::Download) if item.local.is_some() => Action::Conflict,
            // 副本在别处处理，原文件在这边删的
            (Some(Action::DeleteLocal), Action::DeleteRemote) => Action::Download,
            _ => continue,
        };
    }
}

fn plan_each(sides: &Sides<'_>) -> Vec<Item> {
    let keys: BTreeSet<&String> = sides.local.keys().chain(sides.remote.keys()).chain(sides.base.keys()).collect();
    keys.into_iter()
        .filter(|key| !sides.skip.contains(*key))
        .filter_map(|key| {
            let (local, remote, base) = (sides.local.get(key), sides.remote.get(key), sides.base.get(key));
            let action = decide(local, remote, base, sides.identical.contains(key))?;
            let any = local.map(|l| &l.file.path).or(remote.map(|r| &r.path)).or(base.map(|b| &b.path))?;
            Some(Item {
                key: key.clone(),
                path: any.clone(),
                remote_path: remote.map(|r| &r.path).or(base.map(|b| &b.path)).unwrap_or(any).clone(),
                action,
                local: local.map(|l| l.file.stamp),
                remote: remote.map(|r| r.version.clone()),
                hash: local.and_then(|l| l.hash.clone()),
            })
        })
        .collect()
}

fn decide(local: Option<&Local>, remote: Option<&RemoteFile>, base: Option<&BaseEntry>, identical: bool) -> Option<Action> {
    let Some(base) = base else {
        return match (local, remote) {
            (Some(_), None) => Some(Action::Upload),
            (None, Some(_)) => Some(Action::Download),
            (Some(_), Some(_)) if identical => Some(Action::Record),
            (Some(_), Some(_)) => Some(Action::Conflict),
            (None, None) => None,
        };
    };
    let local_changed = local.map(|l| l.file.stamp != base.stamp() && l.hash.as_deref() != Some(&base.hash));
    let remote_changed = remote.map(|r| !r.version.same_as(&base.remote));
    match (local_changed, remote_changed) {
        (Some(false), Some(false)) => local.is_some_and(|l| l.file.stamp != base.stamp()).then_some(Action::Record),
        (Some(true), Some(false)) => Some(Action::Upload),
        (Some(false), Some(true)) => Some(Action::Download),
        (Some(true), Some(true)) => Some(Action::Conflict),
        (None, Some(false)) => Some(Action::DeleteRemote),
        (Some(false), None) => Some(Action::DeleteLocal),
        // 一边删了、另一边改了：留改过的
        (None, Some(true)) => Some(Action::Download),
        (Some(true), None) => Some(Action::Upload),
        (None, None) => Some(Action::Forget),
    }
}

/// 一次要删的文件多得不正常（文件夹被挪走、云端被清空时就会这样），执行之前要用户再确认一遍
pub fn deletes_too_many(items: &[Item], known: usize) -> bool {
    let n = items.iter().filter(|i| matches!(i.action, Action::DeleteLocal | Action::DeleteRemote)).count();
    n > 10 || (n > 2 && n * 5 > known) || (n > 0 && n == known && known > 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(n: u64) -> Stamp {
        Stamp { size: n, modified: n }
    }

    fn version(n: u64) -> RemoteVersion {
        RemoteVersion::new(Some(&n.to_string()), None, n)
    }

    fn base(n: u64) -> BaseEntry {
        BaseEntry { path: "a".into(), hash: n.to_string(), size: n, modified: n, remote: version(n) }
    }

    /// 参数是内容的版本号，0 表示没有这个文件
    fn action(local: u64, remote: u64, known: u64, identical: bool) -> Option<Action> {
        let local = (local > 0).then(|| Local { file: LocalFile { path: "a".into(), stamp: stamp(local) }, hash: Some(local.to_string()) });
        let remote = (remote > 0).then(|| RemoteFile { path: "a".into(), version: version(remote) });
        decide(local.as_ref(), remote.as_ref(), (known > 0).then(|| base(known)).as_ref(), identical)
    }

    #[test]
    fn every_combination() {
        use Action::*;
        for (local, remote, known, expected) in [
            // 第一次同步：只合并，不删除
            (1, 0, 0, Some(Upload)),
            (0, 1, 0, Some(Download)),
            (1, 2, 0, Some(Conflict)),
            // 有记录
            (1, 1, 1, None),
            (2, 1, 1, Some(Upload)),
            (1, 2, 1, Some(Download)),
            (2, 3, 1, Some(Conflict)),
            (0, 1, 1, Some(DeleteRemote)),
            (1, 0, 1, Some(DeleteLocal)),
            (0, 2, 1, Some(Download)),
            (2, 0, 1, Some(Upload)),
            (0, 0, 1, Some(Forget)),
        ] {
            assert_eq!(action(local, remote, known, false), expected, "{local} {remote} {known}");
        }
        assert_eq!(action(1, 2, 0, true), Some(Record));
    }

    #[test]
    fn touching_a_file_is_not_a_change() {
        let local = Local { file: LocalFile { path: "a".into(), stamp: Stamp { size: 1, modified: 99 } }, hash: Some("1".into()) };
        let remote = RemoteFile { path: "a".into(), version: version(1) };
        assert_eq!(decide(Some(&local), Some(&remote), Some(&base(1)), false), Some(Action::Record));
        // 时间变了、云端也变了：内容没改过，直接取云端的
        let newer = RemoteFile { path: "a".into(), version: version(2) };
        assert_eq!(decide(Some(&local), Some(&newer), Some(&base(1)), false), Some(Action::Download));
    }

    #[test]
    fn skipped_files_are_left_out_and_spelling_is_kept() {
        let local = BTreeMap::from([("a".to_string(), Local { file: LocalFile { path: "A".into(), stamp: stamp(2) }, hash: Some("2".into()) })]);
        let remote = BTreeMap::from([("a".to_string(), RemoteFile { path: "a".into(), version: version(1) })]);
        let known = BTreeMap::from([("a".to_string(), base(1)), ("b".to_string(), base(1))]);
        let none = HashSet::new();
        let sides = Sides { local: &local, remote: &remote, base: &known, skip: &none, identical: &none };
        let items = plan(&sides);
        assert_eq!((items[0].path.as_str(), items[0].remote_path.as_str(), items[0].action), ("A", "a", Action::Upload));
        assert_eq!(items[1].action, Action::Forget);
        let skip = HashSet::from(["a".to_string(), "b".to_string()]);
        assert!(plan(&Sides { skip: &skip, ..sides }).is_empty());
    }

    #[test]
    fn a_resolved_conflict_keeps_the_original() {
        let (note, copy) = ("夹/a.md", "夹/a (conflict copy 2026-01-01 093012).md");
        let none = HashSet::new();
        // 返回（副本，原文件）怎么办；`there` 里的版本号不是 1 就是别的电脑改过
        let actions = |here: &[&str], there: &[(&str, u64)]| {
            let file = |p: &&str| (p.to_string(), Local { file: LocalFile { path: p.to_string(), stamp: stamp(1) }, hash: None });
            let local = here.iter().map(file).collect();
            let remote = there.iter().map(|(p, v)| (p.to_string(), RemoteFile { path: p.to_string(), version: version(*v) })).collect();
            let known = [note, copy].map(|p| (p.to_string(), base(1))).into();
            let items = plan(&Sides { local: &local, remote: &remote, base: &known, skip: &none, identical: &none });
            items.into_iter().map(|i| i.action).collect::<Vec<_>>()
        };
        assert_eq!(actions(&[note], &[(copy, 1)]), [Action::DeleteRemote, Action::Upload]);
        assert_eq!(actions(&[copy], &[(note, 1)]), [Action::DeleteLocal, Action::Download]);
        assert_eq!(actions(&[note], &[(copy, 1), (note, 2)]), [Action::DeleteRemote, Action::Conflict]);
        // 两份是同一边删的，那就是真的不要了
        assert_eq!(actions(&[], &[(note, 1), (copy, 1)]), [Action::DeleteRemote, Action::DeleteRemote]);
        assert_eq!(actions(&[note, copy], &[]), [Action::DeleteLocal, Action::DeleteLocal]);
    }

    #[test]
    fn too_many_deletions() {
        let items = |n| vec![Item { key: String::new(), path: String::new(), remote_path: String::new(), action: Action::DeleteLocal, local: None, remote: None, hash: None }; n];
        for (n, known, expected) in [(0, 0, false), (1, 1, false), (2, 2, true), (2, 5, false), (3, 10, true), (3, 100, false), (11, 1000, true)] {
            assert_eq!(deletes_too_many(&items(n), known), expected, "{n}/{known}");
        }
    }
}
