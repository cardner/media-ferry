use std::collections::{HashMap, HashSet};
use std::time::Instant;
use walkman_sync::catalog::{Catalog, RefreshOpts};
use walkman_sync::storage;
use walkman_sync::sync::AppConfig;
fn main() {
    let db = std::env::args().nth(1).unwrap();
    let src = AppConfig::load_without_detect().source_dir();
    let mut sets: Vec<HashSet<String>> = Vec::new();
    for i in 0..2 {
        let t = Instant::now();
        let w = storage::walk_source_dirs(&src, &HashMap::new());
        println!("parallel walk #{i}: {} files {} dirs {} failed {:.2}s", w.files.len(), w.dirs.len(), w.failed.len(), t.elapsed().as_secs_f64());
        sets.push(w.files.into_iter().map(|e| storage::fold_rel(&e.0)).collect());
    }
    println!("walk #0 vs #1: missing {} extra {}", sets[0].difference(&sets[1]).count(), sets[1].difference(&sets[0]).count());
    let mut cat = Catalog::open(Some(std::path::Path::new(&db))).unwrap();
    for (name, fast) in [("catalog full", false), ("catalog fast", true), ("catalog fast", true)] {
        let t = Instant::now();
        let s = cat.refresh_source(&src, RefreshOpts { walk: true, enrich: false, fast }, None);
        println!("{name}: {:.2}s +{} upd {} same {} rm {}", t.elapsed().as_secs_f64(), s.added, s.updated, s.unchanged, s.removed);
    }
    let t = Instant::now();
    let v = storage::walk_files(&src, false);
    let seq: HashSet<String> = v.iter().map(|e| storage::fold_rel(&e.0)).collect();
    println!("old sequential walk: {} files {:.2}s; vs parallel missing {} extra {}", v.len(), t.elapsed().as_secs_f64(), seq.difference(&sets[0]).count(), sets[0].difference(&seq).count());
}
