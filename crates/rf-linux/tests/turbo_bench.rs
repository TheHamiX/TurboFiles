// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>

#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use rf_linux::fastcopy;
use rf_linux::fastdelete;
use rf_linux::fileops::{Tracker, Transfer};
use rf_linux::foldersize;
use rf_linux::listing;
use rf_linux::search::{self, SearchQuery};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let base = if Path::new("/var/tmp").is_dir() {
            PathBuf::from("/var/tmp")
        } else {
            std::env::temp_dir()
        };
        let p = base.join(format!("rf-linux-bench-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).expect("create bench scratch dir");
        Self(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn quiet_tracker() -> Arc<Tracker> {
    Arc::new(Tracker::new(Box::new(|_, _, _| {}), Arc::new(AtomicBool::new(false))))
}

fn median_duration(mut runs: Vec<Duration>) -> Duration {
    runs.sort();
    runs[runs.len() / 2]
}

fn bench_runs<F>(name: &str, n: usize, mut f: F) -> Duration
where
    F: FnMut(usize),
{
    let mut times = Vec::with_capacity(n);
    for i in 0..n {
        let t0 = Instant::now();
        f(i);
        times.push(t0.elapsed());
    }
    let med = median_duration(times.clone());
    let ms: Vec<String> = times.iter().map(|d| format!("{:.1}ms", d.as_secs_f64() * 1000.0)).collect();
    println!("BENCH {name}: runs=[{}] median={:.2}ms", ms.join(", "), med.as_secs_f64() * 1000.0);
    med
}

#[test]
#[ignore]
fn linux_turbo_benchmarks() {
    let scratch = Scratch::new("suite");
    println!("BENCH root: {}", scratch.0.display());

    // 1. list_dir_100k: 100,000 empty files in one directory
    let list_dir_path = scratch.0.join("list_100k");
    fs::create_dir_all(&list_dir_path).unwrap();
    for i in 0..100_000u32 {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(list_dir_path.join(format!("item_{i:06}.txt")))
            .unwrap();
    }
    let cancel = || false;
    let med_list = bench_runs("list_dir_100k", 3, |_| {
        let mut count = 0usize;
        let total = listing::list_dir(&list_dir_path, 4096, &cancel, &mut |b| {
            count += b.len();
        })
        .expect("list_dir_100k");
        assert_eq!(total, 100_000);
        assert_eq!(count, 100_000);
    });
    println!("BENCH list_dir_100k throughput: {:.0} entries/s", 100_000.0 / med_list.as_secs_f64());
    let _ = fs::remove_dir_all(&list_dir_path);

    // 2. copy_10k_small: 10 subdirs x 1,000 files of 4 KiB (40 MiB total)
    let small_src = scratch.0.join("small_src");
    fs::create_dir_all(&small_src).unwrap();
    let payload = vec![0x5Au8; 4096];
    for d in 0..10u32 {
        let sub = small_src.join(format!("d{d:02}"));
        fs::create_dir_all(&sub).unwrap();
        for f in 0..1_000u32 {
            fs::write(sub.join(format!("f_{f:04}.bin")), &payload).unwrap();
        }
    }
    let med_small = bench_runs("copy_10k_small", 3, |run_idx| {
        let dst = scratch.0.join(format!("small_dst_{run_idx}"));
        let t = quiet_tracker();
        let ok = fastcopy::transfer(Transfer::Copy, std::slice::from_ref(&small_src), &dst, t).expect("copy_10k_small");
        assert!(ok);
        let _ = fs::remove_dir_all(&dst);
    });
    println!("BENCH copy_10k_small rate: {:.0} files/s", 10_000.0 / med_small.as_secs_f64());
    let _ = fs::remove_dir_all(&small_src);

    // 3. copy_256m_large: single 256 MiB file
    let big_src_dir = scratch.0.join("big_src");
    fs::create_dir_all(&big_src_dir).unwrap();
    let big_file = big_src_dir.join("big_256m.bin");
    {
        use std::io::Write;
        let mut f = fs::File::create(&big_file).unwrap();
        let chunk = vec![0xA5u8; 4 * 1024 * 1024];
        for _ in 0..64 {
            f.write_all(&chunk).unwrap();
        }
        f.sync_all().unwrap();
    }
    let med_big = bench_runs("copy_256m_large", 3, |run_idx| {
        let dst = scratch.0.join(format!("big_dst_{run_idx}"));
        let t = quiet_tracker();
        let ok = fastcopy::transfer(Transfer::Copy, std::slice::from_ref(&big_file), &dst, t).expect("copy_256m_large");
        assert!(ok);
        let _ = fs::remove_dir_all(&dst);
    });
    println!("BENCH copy_256m_large throughput: {:.1} MB/s", 256.0 / med_big.as_secs_f64());
    let _ = fs::remove_dir_all(&big_src_dir);

    // 4. delete_20k_bulk: 20 subdirs x 1,000 files (only timing delete_permanent)
    let mut del_times = Vec::with_capacity(3);
    for run_idx in 0..3 {
        let del_root = scratch.0.join(format!("del_{run_idx}"));
        fs::create_dir_all(&del_root).unwrap();
        for d in 0..20u32 {
            let sub = del_root.join(format!("d{d:02}"));
            fs::create_dir_all(&sub).unwrap();
            for f in 0..1_000u32 {
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(sub.join(format!("x_{f:04}.tmp")))
                    .unwrap();
            }
        }
        let t = quiet_tracker();
        let threads = fastdelete::threads_for(std::slice::from_ref(&del_root));
        let t0 = Instant::now();
        let ok = fastdelete::delete_permanent(std::slice::from_ref(&del_root), t, threads).expect("delete_20k_bulk");
        let elapsed = t0.elapsed();
        assert!(ok);
        del_times.push(elapsed);
    }
    let med_del = median_duration(del_times.clone());
    let del_ms: Vec<String> = del_times.iter().map(|d| format!("{:.1}ms", d.as_secs_f64() * 1000.0)).collect();
    println!(
        "BENCH delete_20k_bulk: runs=[{}] median={:.2}ms rate={:.0} files/s",
        del_ms.join(", "),
        med_del.as_secs_f64() * 1000.0,
        20_000.0 / med_del.as_secs_f64()
    );

    // 5. search_20k & foldersize_20k: 200 subdirs x 100 files (50 matches for "needle_target")
    let tree_root = scratch.0.join("tree_20k");
    fs::create_dir_all(&tree_root).unwrap();
    let mut expected_hits = 0usize;
    for d in 0..200u32 {
        let sub = tree_root.join(format!("sub_{d:03}"));
        fs::create_dir_all(&sub).unwrap();
        for f in 0..100u32 {
            let name = if d % 4 == 0 && f == 0 {
                expected_hits += 1;
                format!("doc_needle_target_{d:03}_{f:03}.txt")
            } else {
                format!("normal_file_{d:03}_{f:03}.dat")
            };
            fs::write(sub.join(name), b"abcd").unwrap();
        }
    }
    assert_eq!(expected_hits, 50);

    let med_search = bench_runs("search_20k", 3, |_| {
        let q = SearchQuery {
            root: tree_root.clone(),
            pattern: "needle_target".into(),
            include_hidden: false,
            max_results: 1000,
        };
        let mut hits = Vec::new();
        let stats = search::search(&q, &|| false, &mut |batch| hits.extend(batch)).expect("search_20k");
        println!("  search_20k hits={} dirs={} entries={}", hits.len(), stats.dirs_scanned, stats.entries_scanned);
    });
    println!("BENCH search_20k rate: {:.0} entries/s", 20_000.0 / med_search.as_secs_f64());

    let med_fsize = bench_runs("foldersize_20k", 3, |_| {
        let fs_res = foldersize::folder_size(&tree_root, &|| false, &mut |_| {}).expect("foldersize_20k");
        assert_eq!(fs_res.files, 20_000);
        assert_eq!(fs_res.dirs, 200);
        assert_eq!(fs_res.bytes, 20_000 * 4);
    });
    println!("BENCH foldersize_20k rate: {:.0} files/s", 20_000.0 / med_fsize.as_secs_f64());

    let _ = fs::remove_dir_all(&tree_root);
}
