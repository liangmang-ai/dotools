use super::*;
use crate::index::file_item;
use chrono::{Duration, Utc};
use dotools_platform::DiscoveredApp;
use dotools_protocol::*;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "dotools-search-{}-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn file(&self, path: &str) -> PathBuf {
        let p = self.0.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, []).unwrap();
        p
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn app(path: &str) -> DiscoveredApp {
    DiscoveredApp {
        app_id: "app:wechat".into(),
        name: "WeChat".into(),
        localized_name: Some("微信".into()),
        path: path.into(),
        icon: None,
    }
}

#[test]
fn unicode_titles_match_canonical_forms_width_and_diacritic_variants() {
    for (title, query) in [
        ("re\u{301}sume\u{301}.pdf", "résumé"),
        ("résumé.pdf", "re\u{301}sume\u{301}"),
        ("résumé.pdf", "resume"),
        ("resume.pdf", "résumé"),
        ("report.pdf", "ｒｅｐｏｒｔ"),
        ("ＲＥＰＯＲＴ.pdf", "report"),
    ] {
        let mut index = SearchIndex::default();
        index.upsert(file_item(Path::new(title), false), &[]);
        let results = index.search(query, 1);
        assert_eq!(results.len(), 1, "{title} / {query}");
        assert_eq!(
            results[0].title, title,
            "retain the original title and target"
        );
    }
}

#[test]
fn mixed_unicode_titles_preserve_literal_prefix_priority() {
    for name in ["Report—终稿.pdf", "Report📋.pdf"] {
        let mut index = SearchIndex::default();
        for title in [name, "oldreportx.pdf"] {
            index.upsert(file_item(Path::new(title), false), &[]);
        }
        assert_eq!(index.search("report", 2)[0].title, name);
    }
}

#[test]
fn s04_chinese_pinyin_initials_resolve_distinct_launch_targets() {
    let mut index = SearchIndex::default();
    let first = index.index_app(&app("/Applications/WeChat.app"));
    index.index_app(&app("/other/WeChat.app"));
    for q in ["wx", "WX", "微信", "weixin", "wexn", "WeChat"] {
        let hits = index.search(q, 5);
        assert_eq!(hits.len(), 2, "{q}");
        assert_ne!(hits[0].source_hint, hits[1].source_hint);
        let item = hits.iter().find(|item| item.id == first).unwrap();
        assert!(
            matches!(&item.primary_action, ActionSpec::LaunchApp { app_id, .. } if app_id == "/Applications/WeChat.app")
        );
    }
}

#[test]
fn common_polyphones_resolve_in_compound_titles_and_umlaut_input_variants() {
    for (name, queries) in [
        ("重庆", ["chongqing", "cq", "重庆"]),
        ("网易云音乐", ["yinyue", "wyyyy", "wangyiyunyinyue"]),
        ("招商银行", ["yinhang", "zsyh", "zhaoshangyinhang"]),
        ("会计", ["kuaiji", "kj", "会计"]),
        ("长城", ["changcheng", "cc", "长城"]),
        ("绿色", ["lvse", "luse", "lüse"]),
        ("差旅报销", ["chailv", "chailu", "chailü"]),
    ] {
        let mut index = SearchIndex::default();
        index.upsert(file_item(Path::new(name), false), &[]);
        for q in queries {
            assert_eq!(index.search(q, 3).len(), 1, "{name} {q}");
        }
    }
}

#[test]
fn office_filenames_preserve_word_boundaries_in_pinyin() {
    let corpus = [
        ("项目执行情况.xlsx", "zhixing", "zxqk"),
        ("年会计划.docx", "nianhui", "nhjh"),
        ("出行业务.docx", "chuxing", "cxyw"),
        ("严重复杂问题.md", "yanzhong", "yzfz"),
        ("快乐队伍.txt", "kuaile", "kldw"),
        ("成长沙龙.pptx", "chengzhang", "czsl"),
        ("会计报告.pdf", "kuaiji", "kjbg"),
        ("重庆银行.txt", "chongqingyinhang", "cqyh"),
    ];
    let mut index = SearchIndex::default();
    for (title, ..) in corpus {
        index.upsert(file_item(Path::new(title), false), &[]);
    }
    for (title, full, initials) in corpus {
        for query in [full, initials] {
            let hits = index.search(query, corpus.len());
            assert_eq!(
                hits.first().map(|r| r.title.as_str()),
                Some(title),
                "{query}"
            );
        }
    }
    assert!(
        index
            .search("kuaiji", 10)
            .iter()
            .all(|r| r.title != "年会计划.docx")
    );
}

#[test]
fn office_filename_corpus_measures_top_hit_recall() {
    // Keep this corpus fixed when evaluating a change. It covers office
    // documents, uncommon readings and controls without polyphonic words.
    let corpus = [
        ("重新提交.docx", "chongxintijiao", "cxtj"),
        ("批量重命名.xlsx", "chongmingming", "plcmm"),
        ("长期规划.pdf", "changqi", "cqgh"),
        ("差旅报销.xlsx", "chailv", "clbx"),
        ("预算调整.xlsx", "tiaozheng", "ystz"),
        ("还款记录.csv", "huankuan", "hkjl"),
        ("校对清单.txt", "jiaodui", "jdqd"),
        ("出差申请.docx", "chuchai", "ccsq"),
        ("合同重签.pdf", "chongqian", "htcq"),
        ("密码重置.md", "chongzhi", "mmcz"),
        ("需求调研.docx", "diaoyan", "xqdy"),
        ("调休申请.pdf", "tiaoxiu", "txsq"),
        ("工作时长.csv", "shichang", "gzsc"),
        ("延长保修.docx", "yanchang", "ycbx"),
        ("地址校验.md", "jiaoyan", "dzjy"),
        ("设备校准.pdf", "jiaozhun", "sbjz"),
        ("归还登记.xlsx", "guihuan", "ghdj"),
        ("重新安排计划.pdf", "chongxinanpai", "cxapjh"),
        ("会议纪要.docx", "huiyijiyao", "hyjy"),
        ("项目预算.xlsx", "xiangmuyusuan", "xmys"),
        ("银行流水.pdf", "yinhang", "yhls"),
        ("年度总结.pptx", "nianduzongjie", "ndzj"),
        ("客户名单.csv", "kehumingdan", "khmd"),
        ("采购合同.pdf", "caigouhetong", "cght"),
    ];
    let root = Temp::new();
    for (title, ..) in corpus {
        root.file(title);
    }
    let mut index = SearchIndex::default();
    index.scan_directory(&root.0).unwrap();
    let mut misses = Vec::new();
    for (title, full, initials) in corpus {
        for query in [full, initials] {
            let hits = index.search(query, 1);
            if hits.first().is_none_or(|item| item.title != title) {
                misses.push((title, query));
            }
        }
    }
    let total = corpus.len() * 2;
    eprintln!("office top-1 recall: {}/{}", total - misses.len(), total);
    assert!(misses.is_empty(), "{misses:?}");
}

#[test]
fn polyphonic_office_titles_do_not_generate_combinations() {
    let mixed = "重新调整重命名差旅校对".repeat(8);
    let forms = crate::app_bindings(&mixed);
    assert!(forms.len() <= 7);
    assert!(forms.contains(&"chongxintiaozhengchongmingmingchailvjiaodui".repeat(8)));
}

#[test]
fn multiword_queries_require_every_word_across_chinese_pinyin_and_initials() {
    let mut index = SearchIndex::default();
    index.upsert(file_item(Path::new("项目预算明细.xlsx"), false), &[]);
    index.upsert(file_item(Path::new("项目清单.xlsx"), false), &[]);
    index.index_app(&DiscoveredApp {
        app_id: "vscode".into(),
        name: "Visual Studio Code".into(),
        localized_name: None,
        path: "/apps/Code.app".into(),
        icon: None,
    });
    for query in [
        "项目 预算",
        "xiangmu yusuan",
        "xm ys",
        "项目ys",
        "xm预算",
        "预算\t  xiangmu",
        "xm　预算 mingxi",
        "ys 项目 xlsx",
    ] {
        let hits = index.search(query, 5);
        assert_eq!(hits.len(), 1, "{query}");
        assert_eq!(hits[0].title, "项目预算明细.xlsx");
        assert_eq!(index.search_without_history(query, 5), hits);
    }
    assert!(index.search("项目 absent", 5).is_empty());
    assert_eq!(
        index.search("code VISUAL", 1)[0].title,
        "Visual Studio Code"
    );
}

#[test]
fn only_manual_keyword_triggers_can_outrank_exact_application_names() {
    let mut index = SearchIndex::default();
    index.index_app(&DiscoveredApp {
        app_id: "app:notes".into(),
        name: "Notes".into(),
        localized_name: Some("笔记本".into()),
        path: "/apps/Notes.app".into(),
        icon: None,
    });
    let shortcut = parse_strict_plugin_str(r#"{
        "schema_version":1,"api_version":1,"version":"1","id":"team-notes","name":"团队笔记",
        "runtime":"declarative","kind":"shortcut",
        "triggers":[{"type":"keyword","keywords":["notes"]},{"type":"prefix","keywords":["笔记本"]}],
        "metadata":{"aliases":"备忘录","origin":"user_manual"},
        "action":{"type":"open_url","url":"https://example.com"},
        "permissions":[{"kind":"open_url","schemes":["https"]}]}"#).unwrap();
    for origin in [
        PluginOrigin::UserManual,
        PluginOrigin::AiCreated,
        PluginOrigin::Community,
    ] {
        index.index_plugin_with_origin(&shortcut, origin);
        let item = index.search("团队笔记", 1).pop().unwrap();
        index.set_pinned(&item, Some(0));
        index.record_execution(&item, ExecutionOutcome::Succeeded, false);
        for q in ["notes", "笔记本", "备忘录"] {
            let expected = if origin == PluginOrigin::UserManual && q == "notes" {
                ItemKind::Shortcut
            } else {
                ItemKind::Application
            };
            assert_eq!(index.search(q, 1)[0].kind, expected, "{origin:?} {q}");
            assert_eq!(index.search_without_history(q, 1)[0].kind, expected);
        }
    }
}

#[test]
fn tied_files_cannot_displace_application_and_command_titles() {
    let root = Temp::new();
    for i in 0..12 {
        root.file(&format!("Report {i}.pdf"));
    }
    let mut index = SearchIndex::default();
    index.scan_directory(&root.0).unwrap();
    index.index_app(&DiscoveredApp {
        name: "Report Manager".into(),
        localized_name: None,
        ..app("/apps/report")
    });
    let mut shortcut = parse_strict_plugin_str(r#"{
        "schema_version":1,"api_version":1,"version":"1","id":"a-report","name":"Report Analytics",
        "runtime":"declarative","kind":"shortcut","triggers":[{"type":"keyword","keywords":["analytics"]}],
        "action":{"type":"open_url","url":"https://example.com"},
        "permissions":[{"kind":"open_url","schemes":["https"]}]}"#).unwrap();
    index.index_plugin(&shortcut);
    shortcut.id = "z-report".into();
    shortcut.name = "Report Log".into();
    index.index_plugin(&shortcut);
    for hits in [
        index.search("report", 9),
        index.search_without_history("report", 9),
    ] {
        assert_eq!(hits[0].title, "Report Log");
        assert_eq!(hits[1].title, "Report Manager");
        assert_eq!(hits[2].title, "Report Analytics");
        assert!(hits[3..].iter().all(|item| item.kind == ItemKind::File));
    }
    // Stronger file matches must still win.
    root.file("Report");
    index.scan_directory(&root.0).unwrap();
    assert_eq!(index.search("report", 1)[0].kind, ItemKind::File);
}

#[test]
fn longest_prefix_supplies_only_its_argument_even_when_empty() {
    let mut index = SearchIndex::default();
    let shortcut = parse_strict_plugin_str(r#"{
        "schema_version":1,"api_version":1,"version":"1","id":"lookup","name":"Lookup",
        "runtime":"declarative","kind":"shortcut","triggers":[{"type":"prefix","keywords":["gh","my","my search"]}],
        "action":{"type":"open_url","url":"https://example.com"},
        "permissions":[{"kind":"open_url","schemes":["https"]}]}"#).unwrap();
    index.index_plugin(&shortcut);
    for (q, expected) in [
        ("gh", ""),
        ("GH  ", ""),
        ("my search", ""),
        ("MY Search Rust", "Rust"),
        ("my\tsearch　Rust 中文", "Rust 中文"),
        ("my searching", "searching"),
    ] {
        for hits in [index.search(q, 1), index.search_without_history(q, 1)] {
            assert!(
                matches!(&hits[0].primary_action, ActionSpec::RunPlugin { input: Some(s), .. } if s == expected),
                "{q}"
            );
        }
    }
}

#[test]
fn shortcuts_aliases_prefixes_win_over_pins_and_frecency() {
    let mut index = SearchIndex::default();
    let mut m = parse_strict_plugin_str(r#"{
        "schema_version":1,"api_version":1,"version":"1","id":"dotools-repo","name":"项目",
        "runtime":"declarative","kind":"shortcut","triggers":[{"type":"keyword","keywords":["repo"]},{"type":"prefix","keywords":["find"]}],
        "metadata":{"aliases":"dotools,open"},"action":{"type":"open_url","url":"https://github.com/liangmang-ai/dotools"},
        "permissions":[{"kind":"open_url","schemes":["https"]}]}"#).unwrap();
    let id = index.index_plugin(&m);
    let item = file_item(Path::new("/repository"), false);
    index.upsert(item.clone(), &[]);
    index.set_pinned(&item, Some(1));
    for _ in 0..100 {
        index.record_execution(&item, ExecutionOutcome::Succeeded, false);
    }
    for q in ["xm", "xiangmu", "repo", "OPEN", "项目"] {
        assert_eq!(index.search(q, 1)[0].id, id, "{q}");
    }
    let hit = index.search("FIND Rust 中文", 1).pop().unwrap();
    assert!(
        matches!(hit.primary_action, ActionSpec::RunPlugin { input: Some(s), .. } if s=="Rust 中文")
    );
    m.kind = PluginKind::Plugin;
    m.id = "other".into();
    m.name = "插件".into();
    index.index_plugin(&m);
    assert_eq!(index.search("chajian", 1)[0].kind, ItemKind::Plugin);
}

#[test]
fn s05_custom_directories_support_pinyin_and_distinguish_same_name_hits() {
    let temp = Temp::new();
    let local = temp.file("docs/项目预算明细.xlsx");
    let mut index = SearchIndex::default();
    let docs = temp.0.join("docs");
    index.scan_directory(&docs).unwrap();
    for q in [
        "项目",
        "预算明细",
        "xiangmuyusuanmingxi",
        "xmysmx",
        "xmysmx.xlsx",
        "xlsx",
    ] {
        assert_eq!(index.search(q, 10)[0].title, "项目预算明细.xlsx", "{q}");
    }
    temp.file("other/项目预算明细.xlsx");
    temp.file("other/.git/项目预算明细.xlsx");
    index
        .scan_directories(&[docs, temp.0.join("other")])
        .unwrap();
    // A history entry and a scan of the same file share one result.
    let hit = file_item(&local, false);
    assert!(index.record_execution(&hit, ExecutionOutcome::Succeeded, false));
    let hits = index.search("xmysmx", 10);
    assert_eq!(hits.len(), 2);
    assert_ne!(hits[0].source_hint, hits[1].source_hint);
}

#[test]
fn s06_history_requires_success_and_never_clears_pins_or_leaks_private_items() {
    let mut index = SearchIndex::default();
    let a = file_item(Path::new("/a/target"), false);
    let b = file_item(Path::new("/b/target"), false);
    index.upsert(a.clone(), &[]);
    index.upsert(b.clone(), &[]);
    assert_eq!(index.search("target", 2)[0].id, a.id);
    assert!(!index.record_execution(&b, ExecutionOutcome::Failed, false));
    assert!(!index.record_execution(&b, ExecutionOutcome::OutcomeUnknown, false));
    assert!(!index.record_execution(&b, ExecutionOutcome::Succeeded, true));
    for kind in [ItemKind::Clipboard, ItemKind::Reminder] {
        let mut private = b.clone();
        private.kind = kind;
        assert!(!index.record_execution(&private, ExecutionOutcome::Succeeded, false));
    }
    assert!(index.search("", 5).is_empty());
    assert!(index.record_execution(&b, ExecutionOutcome::Succeeded, false));
    assert_eq!(index.search("target", 2)[0].id, b.id);
    index.set_pinned(&a, Some(1));
    assert!(index.search("  ", 2)[0].pinned);
    index.remove_history(&b.id);
    assert_eq!(index.search("", 2).len(), 1);
    index.record_execution(&b, ExecutionOutcome::Succeeded, false);
    index.clear_history();
    assert_eq!(index.search("", 2)[0].id, a.id);
    index.set_pinned(&a, None);
    assert!(index.search("", 2).is_empty());
    assert_eq!(index.search("target", 2)[0].id, a.id);
}

#[test]
fn s06_storage_snapshot_stale_and_frequency_decay() {
    let mut index = SearchIndex::default();
    let history = |path, days, count, stale| {
        let item = file_item(Path::new(path), false);
        HistoryEntry {
            item_id: item.id,
            kind: item.kind,
            title: item.title,
            subtitle: None,
            target: item.target,
            use_count: count,
            last_used_at: Utc::now() - Duration::days(days),
            stale,
        }
    };
    let recent = history("/z/doc", 0, 3, false);
    let old = history("/a/doc", 365, 200, false);
    let stale = history("/b/gone", 1, 2, true);
    let pin = PinnedItem {
        item_id: old.item_id.clone(),
        kind: old.kind,
        title: old.title.clone(),
        subtitle: None,
        target: old.target.clone(),
        sort_order: 0,
        pinned_at: Utc::now(),
    };
    index.set_recent(&[old.clone(), recent.clone(), stale], &[]);
    assert_eq!(index.search("doc", 2)[0].id, recent.item_id);
    assert!(index.search("gone", 1)[0].stale);
    index.set_recent(&[recent], &[pin]);
    assert_eq!(index.search("", 2)[0].id, old.item_id);
    assert!(index.search("gone", 1).is_empty());
}

#[test]
fn folders_packages_and_hidden_entries_survive_rescans() {
    let root = Temp::new();
    root.file("项目资料/notes.txt");
    root.file("Foo.app/Contents/inner.plist");
    root.file("Vacation.PhotosLibrary/inner.jpg");
    root.file(".DS_Store");
    root.file(".secrets/inner.txt");
    let mut index = SearchIndex::default();
    index.scan_directory(&root.0).unwrap();
    for rescan in [false, true] {
        if rescan {
            for dir in ["项目资料", "Foo.app", "Foo.app/Contents", ".secrets"] {
                index.rescan_subtree(root.0.join(dir)).unwrap();
            }
        }
        for q in ["项目资料", "xmzl", "foo", "vacation"] {
            let hits = index.search(q, 10);
            assert_eq!(hits.len(), 1, "{q}");
            assert_eq!(hits[0].kind, ItemKind::Directory);
            assert_eq!(
                index.search_without_history(q, 10)[0].kind,
                ItemKind::Directory
            );
        }
        assert_eq!(index.search("notes", 10)[0].kind, ItemKind::File);
        for q in ["inner", "DS_Store", "secrets", "Contents"] {
            assert!(index.search(q, 10).is_empty(), "{q}");
        }
    }
}

#[test]
fn a_large_subdirectory_cannot_consume_the_desktop_or_all_sibling_slots() {
    let root = Temp::new();
    for n in 0..50 {
        root.file(&format!("a_large/bulk{n}.pdf"));
    }
    root.file("b_small/receipt.txt");
    root.file("z_desktop.txt");
    root.file("venv/ignored1");
    root.file("Pods/ignored2");
    let mut index = SearchIndex::new(IndexConfig {
        max_indexed_files: 5,
        ..Default::default()
    });
    let report = index.scan_directory(&root.0).unwrap();
    assert_eq!(report.indexed, 5);
    assert!(report.truncated && index.file_index_truncated());
    for q in ["desktop", "receipt", "bulk"] {
        assert_eq!(index.search(q, 5).len(), 1, "{q}");
    }
    fs::remove_dir_all(root.0.join("a_large")).unwrap();
    index.rescan_subtree(root.0.join("a_large")).unwrap();
    assert!(!index.file_index_truncated());
    assert_eq!(index.indexed_files(), 3);
    assert!(index.search("ignored", 5).is_empty());
}

#[test]
fn exclusions_and_local_rescan_do_not_touch_siblings() {
    let temp = Temp::new();
    for name in [".git", "target", "node_modules", "Library/Caches", ".cache"] {
        temp.file(&format!("{name}/private"));
    }
    let old = temp.file("a/old");
    let unaffected = temp.file("b/keep");
    let mut index = SearchIndex::default();
    assert!(index.scan_volume(&temp.0, VolumeKind::Network).is_err());
    assert_eq!(index.scan_directory(&temp.0).unwrap().indexed, 5);
    assert!(index.search("private", 5).is_empty());
    fs::remove_file(&old).unwrap();
    fs::remove_file(unaffected).unwrap();
    let new = temp.file("a/new");
    let event = notify::Event::new(notify::EventKind::Any).add_path(new);
    index.compensate(&temp.0, &event).unwrap();
    assert!(index.search("old", 5).is_empty());
    assert_eq!(index.search("new", 5).len(), 1);
    assert_eq!(index.search("keep", 5).len(), 1);
    fs::remove_dir_all(temp.0.join("a")).unwrap();
    index.rescan_subtree(temp.0.join("a")).unwrap();
    assert_eq!(index.indexed_files(), 3);
    assert!(index.rescan_subtree(temp.0.parent().unwrap()).is_err());
}

#[cfg(unix)]
#[test]
fn links_cannot_loop_or_escape_even_on_rescan() {
    let root = Temp::new();
    let outside = Temp::new();
    root.file("a/ok");
    outside.file("secret");
    std::os::unix::fs::symlink(&root.0, root.0.join("a/loop")).unwrap();
    std::os::unix::fs::symlink(&outside.0, root.0.join("link")).unwrap();
    let mut index = SearchIndex::default();
    assert_eq!(index.scan_directory(&root.0).unwrap().indexed, 2);
    index.rescan_subtree(root.0.join("link")).unwrap();
    assert!(index.search("secret", 1).is_empty());
    assert_eq!(index.indexed_files(), 2);
}

#[test]
fn file_budget_preserves_app_priority_and_rescans_stop_at_the_limit() {
    let root = Temp::new();
    for i in 0..6 {
        root.file(&format!("docs/文件{i}"));
    }
    let mut index = SearchIndex::new(IndexConfig {
        max_indexed_files: 2,
        ..Default::default()
    });
    let report = index.scan_directory(&root.0).unwrap();
    assert!(report.truncated);
    assert_eq!(index.indexed_files(), 2);
    index.index_app(&app("/a"));
    assert_eq!(index.search("wx", 1).len(), 1);
    let mut empty = SearchIndex::new(IndexConfig {
        max_indexed_files: 0,
        ..Default::default()
    });
    assert!(empty.scan_directory(&root.0).unwrap().truncated);
    assert_eq!(empty.indexed_files(), 0);
    let mut index = SearchIndex::new(IndexConfig {
        max_indexed_files: 7,
        ..Default::default()
    });
    assert!(!index.scan_directory(&root.0).unwrap().truncated);
    assert_eq!(index.search("docs", 10)[0].kind, ItemKind::Directory);
    assert_eq!(index.search("wj", 10).len(), 6);
    fs::remove_file(root.0.join("docs/文件0")).unwrap();
    index.rescan_subtree(root.0.join("docs")).unwrap();
    assert_eq!(index.search("wj", 10).len(), 5);
    assert_eq!(index.indexed_files(), 6);
}

/// Run with cargo test -p dotools-search --release ten_thousand -- --nocapture.
/// Keep wall-clock assertions out of CI, which runs on heterogeneous machines.
#[test]
fn ten_thousand_filenames_recall_and_latency_sample() {
    let mut index = SearchIndex::default();
    for i in 0..10_000 {
        let title = format!("项目预算明细-{i:05}.xlsx");
        Arc::make_mut(&mut index.files.hot).insert(
            PathBuf::from(&title),
            (crate::matching::Terms::new(&title), false),
        );
    }
    for q in ["预算", "xiangmuyusuan", "xmysmx"] {
        let mut elapsed = Vec::new();
        let samples = if cfg!(debug_assertions) { 1 } else { 100 };
        for _ in 0..samples {
            let start = std::time::Instant::now();
            let rows = index.search(q, 20);
            elapsed.push(start.elapsed());
            assert_eq!(rows.len(), 20);
            assert_eq!(rows[0].title, "项目预算明细-00000.xlsx");
        }
        if samples > 1 {
            elapsed.sort();
            eprintln!("{q}   P95 {:?}", elapsed[94]);
        }
    }
}

#[test]
fn s04_dispatched_application_only_enters_recents_after_success() {
    use dotools_platform::PlatformActions;
    struct Launcher;
    impl PlatformActions for Launcher {
        fn open_url(&self, _: &str) -> DomainResult<()> {
            panic!()
        }
        fn open_path(&self, _: &str) -> DomainResult<()> {
            panic!()
        }
        fn is_window_running(&self, _: &str) -> DomainResult<bool> {
            panic!()
        }
        fn launch_app(&self, id: &str, args: &[String]) -> DomainResult<()> {
            assert!(args.is_empty());
            assert_eq!(id, "/Applications/WeChat.app");
            Ok(())
        }
    }
    let mut index = SearchIndex::default();
    let id = index.index_app(&app("/Applications/WeChat.app"));
    let selected = index.search("wx", 1).pop().unwrap();
    let ActionSpec::LaunchApp { app_id, args, .. } = &selected.primary_action else {
        panic!()
    };
    Launcher.launch_app(app_id, args).unwrap();
    assert!(index.record_execution(&selected, ExecutionOutcome::Succeeded, false));
    assert_eq!(index.search("", 1)[0].id, id);
    index.mark_stale(&id, true);
    assert!(index.search("", 1)[0].stale);
    index.remove_history(&id);
    assert!(index.search("", 1).is_empty());
}

#[test]
#[cfg(any(target_os = "macos", windows))]
fn s04_scan_to_search_uses_display_name_and_original_stem() {
    let temp = Temp::new();
    for stem in ["WeChat", "Notes", "System Settings"] {
        #[cfg(target_os = "macos")]
        fs::create_dir(temp.0.join(format!("{stem}.app"))).unwrap();
        #[cfg(windows)]
        temp.file(&format!("{stem}.exe"));
    }
    let apps = dotools_platform::apps::discover_apps_in(std::slice::from_ref(&temp.0));
    assert_eq!(apps.len(), 3);
    let mut index = SearchIndex::default();
    for app in &apps {
        index.index_app(app);
    }
    for q in [
        "wx",
        "微信",
        "weixin",
        "wechat",
        "备忘录",
        "notes",
        "系统设置",
        "system settings",
    ] {
        assert!(!index.search(q, 1).is_empty(), "{q}");
    }
    assert!(apps.iter().all(|app| app.localized_name.is_some()));
}

#[test]
fn roots_share_one_budget_and_reuse_spare_slots_after_rescans() {
    let dir = Temp::new();
    for i in 0..12 {
        dir.file(&format!("Code/code{i}.rs"));
        dir.file(&format!("Desktop/report{i}.md"));
    }
    dir.file("Desktop/node_modules/ignored");
    dir.file("Code/target/ignored");
    let code = dir.0.join("Code");
    let desktop = dir.0.join("Desktop");
    let mut index = SearchIndex::new(IndexConfig {
        max_indexed_files: 5,
        ..Default::default()
    });
    index.scan_directory(&desktop).unwrap();
    index.scan_directory(&code).unwrap();
    assert_eq!(index.indexed_files(), 5);
    assert_eq!(index.search("report", 10).len(), 3);
    assert_eq!(index.search("code", 10).len(), 2);
    assert!(index.search("ignored", 10).is_empty());
    for i in 1..12 {
        fs::remove_file(code.join(format!("code{i}.rs"))).unwrap();
    }
    index.rescan_subtree(&code).unwrap();
    assert_eq!(index.search("report", 10).len(), 4);
    assert_eq!(index.search("code", 10).len(), 1);
    let added = dir.file("Code/code-new.rs");
    index
        .compensate(
            &code,
            &notify::Event::new(notify::EventKind::Any).add_path(added),
        )
        .unwrap();
    assert_eq!(index.search("report", 10).len(), 3);
    assert_eq!(index.search("code", 10).len(), 2);
}

#[test]
fn monitored_roots_report_coverage_and_do_not_reserve_slots_for_small_folders() {
    let dir = Temp::new();
    for i in 0..12 {
        dir.file(&format!("Code/code{i}.rs"));
        dir.file(&format!("Desktop/report{i}.md"));
    }
    dir.file("Desktop/node_modules/ignored");
    dir.file("Code/target/ignored");
    dir.file("Tiny/only.txt");
    let paths = ["Desktop", "Code", "Tiny", "Missing"].map(|name| dir.0.join(name));
    let mut index = SearchIndex::new(IndexConfig {
        max_indexed_files: 8,
        ..Default::default()
    });
    index.scan_directories(&paths).unwrap();
    assert_eq!(
        index.file_index_roots(),
        [
            (paths[0].clone(), 4, true),
            (paths[1].clone(), 3, true),
            (paths[2].clone(), 1, false),
            (paths[3].clone(), 0, false)
        ]
    );
    assert!(index.search("ignored", 10).is_empty());
    index.scan_directories(&paths[2..]).unwrap();
    assert_eq!(index.indexed_files(), 1);
    assert!(!index.file_index_truncated());
    assert!(index.search("code", 10).is_empty());
}

#[test]
fn desktop_priority_preserves_files_and_shares_the_remainder_after_updates() {
    let dir = Temp::new();
    for i in 0..12 {
        dir.file(&format!("Code/code{i}.rs"));
        dir.file(&format!("Docs/doc{i}.txt"));
    }
    for i in 0..6 {
        dir.file(&format!("Desktop/report{i}.md"));
    }
    let [desktop, code, docs] = ["Desktop", "Code", "Docs"].map(|name| dir.0.join(name));
    let mut index = SearchIndex::new(IndexConfig {
        max_indexed_files: 10,
        ..Default::default()
    });
    index
        .scan_directories_with_desktop(&[desktop.clone(), code, docs], Some(&desktop))
        .unwrap();
    let counts = |index: &SearchIndex| {
        index
            .file_index_roots()
            .into_iter()
            .map(|(_, count, _)| count)
            .collect::<Vec<_>>()
    };
    assert_eq!(counts(&index), [6, 2, 2]);
    assert_eq!(index.search("report", 12).len(), 6);
    for i in 0..4 {
        fs::remove_file(desktop.join(format!("report{i}.md"))).unwrap();
    }
    index.rescan_subtree(&desktop).unwrap();
    assert_eq!(counts(&index), [2, 4, 4]);
    for i in 6..16 {
        dir.file(&format!("Desktop/report{i}.md"));
    }
    index.rescan_subtree(&desktop).unwrap();
    assert_eq!(counts(&index), [10, 0, 0]);
    assert!(
        index
            .file_index_roots()
            .iter()
            .all(|(_, _, truncated)| *truncated)
    );
}

#[test]
fn desktop_priority_survives_an_ancestor_watch_without_double_counting() {
    let dir = Temp::new();
    for i in 0..24 {
        dir.file(&format!("Downloads/large{i}.txt"));
    }
    for i in 0..5 {
        dir.file(&format!("Desktop/客户/client{i}.txt"));
    }
    let desktop = dir.0.join("Desktop");
    let mut index = SearchIndex::new(IndexConfig {
        max_indexed_files: 8,
        ..Default::default()
    });
    index
        .scan_directories_with_desktop(std::slice::from_ref(&dir.0), Some(&desktop))
        .unwrap();
    assert_eq!(index.search("client", 12).len(), 5);
    assert_eq!(
        index.file_index_roots(),
        [(desktop.clone(), 6, false), (dir.0.clone(), 2, true)]
    );
    let removed = desktop.join("客户/client0.txt");
    fs::remove_file(&removed).unwrap();
    index
        .compensate(
            &dir.0,
            &notify::Event::new(notify::EventKind::Any).add_path(removed),
        )
        .unwrap();
    assert_eq!(index.search("client", 12).len(), 4);
    assert!(index.search("client0", 12).is_empty());
    assert_eq!(
        index.file_index_roots(),
        [(desktop, 5, false), (dir.0.clone(), 3, true)]
    );
}

#[test]
fn continuous_phrases_rank_above_ordered_and_reversed_terms() {
    for (query, phrase, ordered, reversed) in [
        (
            "meeting notes",
            "meeting notes 2024-01.md",
            "meeting draft notes.md",
            "notes for meeting.md",
        ),
        (
            "iphone照片",
            "iphone照片合集.zip",
            "iphone 本地照片.zip",
            "照片 iphone.zip",
        ),
        ("c盘", "C盘清理.txt", "C 本地磁盘.txt", "盘点c.txt"),
        (
            "new project",
            "my new project notes.md",
            "new big project.md",
            "project new.md",
        ),
    ] {
        let mut index = SearchIndex::default();
        for title in [reversed, ordered, phrase] {
            index.upsert(file_item(Path::new(title), false), &[]);
        }
        let hits = index.search(query, 3);
        let names: Vec<_> = hits.iter().map(|item| item.title.as_str()).collect();
        assert_eq!(names, [phrase, ordered, reversed], "{query}");
    }
}

#[test]
fn disabled_triggers_do_not_displace_live_exact_matches_or_steal_partial_queries() {
    let mut index = SearchIndex::default();
    index.register_disabled_keywords(["dtqa8427".into()]);
    let mut rows = vec![file_item(Path::new("DotoolsQA_notes_8427.txt"), false)];
    assert!(index.guard_disabled_keyword(" DTQA8427 ", &mut rows));
    assert!(!index.guard_disabled_keyword("dtqa842", &mut rows));
    let exact = file_item(Path::new("dtqa8427"), false);
    rows.push(exact.clone());
    assert!(!index.guard_disabled_keyword("dtqa8427", &mut rows));
    assert_eq!(rows[0], exact);
    rows[0].stale = true;
    assert!(index.guard_disabled_keyword("dtqa8427", &mut rows));
    index.upsert(file_item(Path::new("manual"), false), &["dtqa8427".into()]);
    let mut rows = index.search("dtqa8427", 8);
    assert!(!index.guard_disabled_keyword("dtqa8427", &mut rows));
    assert_eq!(rows[0].title, "manual");
    index.clear_plugins();
    assert!(!index.guard_disabled_keyword("dtqa8427", &mut []));
}
