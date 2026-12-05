//! End-to-end allocation evidence for the offline execution composition.

use mm_app::execution_scenario::run_execution_scenario;

#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

#[test]
fn measures_runtime_composition_allocations() {
    let path = std::env::temp_dir().join(format!("mm-runtime-allocations-{}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    let wal = path.join("runtime.wal");
    let profile = dhat::Profiler::builder().testing().build();
    let result = run_execution_scenario(&wal);
    let heap = dhat::HeapStats::get();
    drop(profile);
    std::fs::remove_dir_all(path).unwrap();
    assert!(result.passed, "{}", result.text);
    println!(
        "offline_runtime allocations={} allocated_bytes={} peak_live_bytes={} final_live_bytes={}",
        heap.total_blocks, heap.total_bytes, heap.max_bytes, heap.curr_bytes,
    );
}
