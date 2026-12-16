# VKing Idle Performance Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Cut VKing's idle cost from about 2.5% of a core with 122 UI wakeups per second to under 0.5%, remove the logo's helper process, and build VM screen textures at most once per drawn frame.

**Architecture:** Six local fixes, each where its measured cause lives. First add an idle benchmark so every later task is measured against the same baseline. Then: finite empty-state animation (CSS), stats-only UI refresh (`window.rs`, `vm_list.rs`), a stats schedule that stops the worker tick when no VM is active (`vmui-core`), logo decoding through GTK's own PNG loader (`logo.rs`), and lazily built SHM/VNC screen textures (`paintable.rs`).

**Tech Stack:** Rust 2024, gtk4-rs 0.11 with feature `v4_14`, `virt` 0.5, libvirt `test:///default` for tests.

**Spec:** `docs/superpowers/specs/2026-12-16-idle-performance-design.md`

## Global Constraints

- Keep the GTK floor at 4.14: the `gtk4` feature stays `v4_14`. No API that needs GTK 4.16 or later.
- No new crate dependencies.
- Commit directly on `main` (user's standing instruction). Never push without the user's OK.
- Commit with `git -c user.email=moritz@wielers.eu commit ...`. End every message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Run `export PATH=$HOME/.cargo/bin:$PATH` before any cargo command.
- CI gates before the last commit: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --release --bin vking`.
- Version: bump `[workspace.package] version` in the root `Cargo.toml` from `0.3.0` to `0.3.1` in the final task.
- A stopped VM must never keep showing its last CPU, RAM, disk or network numbers.

## Review Focus

1. A selected VM stops while the window is open: the details panel and its row must switch to "—" and the stopped-state metrics, not frozen numbers. Pinned by `last_active_vm_stopping_clears_stats` (Task 4).
2. A VM starts while the window is hidden, then the window is shown: stats appear right away, not after a stale gap. Pinned by `showing_window_with_active_vm_samples_now` (Task 4).
3. An SHM read fails while the texture is built lazily: keep the previous frame, no panic, and no retry on every redraw until the next update. Pinned by `failed_build_keeps_previous_frame_until_next_update` (Task 6).
4. The guest changes resolution: the new scanout shows its own frame, never the old one rebuilt on top. Pinned by `ready_frame_is_not_rebuilt_until_marked_dirty` (Task 6).
5. Malformed logo pixel data must fall back to the icon, not panic. Pinned by `downscale_rejects_short_input` (Task 5).

---

### Task 1: Idle benchmark (`--bench-idle`)

**Files:**
- Create: `crates/app/src/bench.rs`
- Modify: `crates/app/src/main.rs` (`mod bench;`, CLI flag, help text, pass-through)
- Modify: `crates/app/src/window.rs` (`build_main_window` gains `bench_idle: bool`; measurement after the first `DomainListUpdated`)
- Modify: `README.md` (one line next to `--bench-startup`)

**Interfaces:**
- Produces: `bench::process_cpu_time() -> std::time::Duration`, `bench::cpu_percent(cpu: Duration, wall: Duration) -> f64`. Output line `BENCH idle_cpu_percent=<x.xx> rss_mb=<y.y> seconds=10`.

- [ ] **Step 1: Write the failing tests in `bench.rs`**

```rust
#[test]
fn cpu_percent_of_one_core() {
    assert_eq!(cpu_percent(Duration::from_millis(250), Duration::from_secs(10)), 2.5);
}

#[test]
fn cpu_percent_with_zero_wall_time_is_zero() {
    assert_eq!(cpu_percent(Duration::from_millis(5), Duration::ZERO), 0.0);
}

#[test]
fn process_cpu_time_increases_with_work() {
    let before = process_cpu_time();
    let mut x = 0u64;
    for i in 0..30_000_000u64 { x = x.wrapping_add(i * i); }
    std::hint::black_box(x);
    assert!(process_cpu_time() > before);
}
```

- [ ] **Step 2: Run them and watch them fail**

Run: `cargo test -p vmui-app bench`
Expected: compile error, `cpu_percent` / `process_cpu_time` not found.

- [ ] **Step 3: Implement `bench.rs`**

`process_cpu_time` uses `libc::getrusage(libc::RUSAGE_SELF, ..)` and returns `ru_utime + ru_stime`. `cpu_percent` returns `100 * cpu / wall` as `f64`, `0.0` for zero wall time.

- [ ] **Step 4: Wire the flag**

`--bench-idle` in `parse_cli` and the help text ("Measure idle CPU over 10 s with the window open, then exit"). In `window.rs`, on the first `DomainListUpdated` with `bench_idle`, start a 3 s `glib::timeout_add_local_once`. It records `process_cpu_time()` and `Instant::now()`, then a second 10 s timeout prints the `BENCH` line with `current_rss_mb()` and closes the window. Treat `bench_idle` like `bench_startup` for the display connect and the startup update check (no graphics connect, no update check).

- [ ] **Step 5: Run the tests and the baseline**

Run: `cargo test -p vmui-app bench && cargo build --release --bin vking && ./target/release/vking --uri test:///default --bench-idle | grep BENCH`
Expected: tests pass. BENCH line with `idle_cpu_percent` around 2–3 (the baseline). Record the number in the commit message.

- [ ] **Step 6: Commit**

```bash
git add crates/app/src/bench.rs crates/app/src/main.rs crates/app/src/window.rs README.md
git commit -m "app: add --bench-idle to measure idle CPU (baseline <x>%)"
```

### Task 2: Finite empty-state animation

**Files:**
- Modify: `crates/app/assets/zaziki-theme.css` (`.empty-state-glyph`)
- Modify: `crates/app/src/theme.rs` (test module)

- [ ] **Step 1: Write the failing test in `theme.rs`**

```rust
#[test]
fn theme_css_has_no_infinite_animation() {
    // An infinite CSS animation redraws the window every frame (120 Hz) for as long as it is visible.
    assert!(!ZAZIKI_CSS.contains("infinite"));
}
```

- [ ] **Step 2: Run it and watch it fail**

Run: `cargo test -p vmui-app theme_css_has_no_infinite_animation`
Expected: FAIL (the CSS contains `infinite`).

- [ ] **Step 3: Change the animation**

`animation: zaziki-empty-float 2.8s ease-in-out 2;` plus `animation-fill-mode: forwards;`, so it floats twice and rests at the last keyframe. Keep the `.reduced-motion` rule. Update the section comment to say why it is finite.

- [ ] **Step 4: Run the test, then measure**

Run: `cargo test -p vmui-app theme && cargo build --release --bin vking && ./target/release/vking --uri test:///default --bench-idle | grep BENCH`
Expected: test passes. `idle_cpu_percent` drops well below the Task 1 baseline (the experiment measured about 0.6).

Then count UI-thread wakeups after the animation has ended:
`./target/release/vking --uri test:///default >/dev/null 2>&1 & P=$!; sleep 10; a=$(awk '/ctxt_switches/{s+=$2} END{print s}' /proc/$P/task/$P/status); sleep 10; b=$(awk '/ctxt_switches/{s+=$2} END{print s}' /proc/$P/task/$P/status); echo $(( (b-a)/10 ))/s; kill $P`
Expected: at most 10 per second (was 122).

- [ ] **Step 5: Commit**

```bash
git add crates/app/assets/zaziki-theme.css crates/app/src/theme.rs
git commit -m "theme: stop the empty-state float after two cycles (was a permanent 120 Hz redraw)"
```

### Task 3: Stats-only UI refresh

**Files:**
- Modify: `crates/app/src/vm_list.rs`
- Modify: `crates/app/src/window.rs`

**Interfaces:**
- Produces: `VmRowWidgets::update_metrics(&self, vm: &VmSummary, stats: Option<&VmStats>)`; `vm_list::sync_row_metrics(rows: &HashMap<String, VmRowWidgets>, vms: &[VmSummary], stats: &HashMap<String, VmStats>)`; in `window.rs`, `enum RefreshScope { Full, StatsOnly, Nothing }`, `fn refresh_scope(ev: &BackendEvent) -> RefreshScope`, and `fn apply_detail_stats(det: &DetailWidgets, vm: &VmSummary, stats: Option<VmStats>)`.

- [ ] **Step 1: Write the failing tests in `window.rs`**

```rust
#[test]
fn stats_ticks_refresh_only_the_numbers() {
    assert_eq!(refresh_scope(&BackendEvent::StatsUpdated(HashMap::new())), RefreshScope::StatsOnly);
}

#[test]
fn domain_list_changes_refresh_everything() {
    assert_eq!(refresh_scope(&BackendEvent::DomainListUpdated(Vec::new())), RefreshScope::Full);
}

#[test]
fn lifecycle_and_errors_do_not_refresh() {
    assert_eq!(refresh_scope(&BackendEvent::BackendError("x".into())), RefreshScope::Nothing);
}
```

(Build `DomainLifecycle` the way its variant is defined in `vmui_core` and assert `Nothing` too.)

- [ ] **Step 2: Run them and watch them fail**

Run: `cargo test -p vmui-app refresh`
Expected: compile error, `refresh_scope` not found.

- [ ] **Step 3: Implement**

- `update_metrics` sets only `metrics_label` (`format_row_metrics`); `update` calls it. `sync_row_metrics` calls `update_metrics` for each VM that has a row (rows hold only the filtered, visible VMs).
- Move the metric-label block of `refresh_detail` (`cpu_val`, `ram_val`, `disk_val`, `net_val`, both running and not-running branches) into `apply_detail_stats` unchanged; `refresh_detail` calls it.
- Add `refresh_stats: Rc<dyn Fn()>`. It borrows state, calls `sync_row_metrics`, and calls `apply_detail_stats` for the selected VM. It never touches rows' structure, pills, buttons, notes or the screen host.
- In the event loop, dispatch on `refresh_scope(&ev)`: `StatsOnly` stores the map and calls `refresh_stats()`; `Full` keeps today's `DomainListUpdated` handling.

- [ ] **Step 4: Run the tests and measure**

Run: `cargo test -p vmui-app && cargo build --release --bin vking && ./target/release/vking --uri test:///default --bench-idle | grep BENCH`
Expected: tests pass; `idle_cpu_percent` at or below Task 2's number.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/vm_list.rs crates/app/src/window.rs
git commit -m "app: stats ticks update only the metric labels, not the whole list and panel"
```

### Task 4: Stats tick only while a VM is active

**Files:**
- Create: `crates/core/src/libvirt/stats_schedule.rs` (with its tests)
- Modify: `crates/core/src/libvirt/mod.rs` (`mod stats_schedule;`)
- Modify: `crates/core/src/libvirt/worker.rs` (loop uses the schedule)

**Interfaces:**
- Produces (crate-private):
  - `StatsSchedule::new() -> Self`: hidden, no active VM.
  - `set_visible(&mut self, visible: bool, now: Instant) -> StatsAction`
  - `set_any_active(&mut self, any_active: bool, now: Instant) -> StatsAction`
  - `wait(&self, now: Instant) -> Option<Duration>`: `None` means block until the next command.
  - `take_due(&mut self, now: Instant) -> bool`: true when a sample is due; schedules the next one `STATS_INTERVAL` (1 s) later.
  - `enum StatsAction { Nothing, SampleNow, Clear }`.
- Rules: sampling is wanted when visible **and** any VM is active. A change from not-wanted to wanted returns `SampleNow` and sets the next tick 1 s out. `set_any_active(false)` while wanted returns `Clear`. `set_visible(false)` returns `Nothing` and keeps the last stats, as today.

- [ ] **Step 1: Write the failing tests in `stats_schedule.rs`**

```rust
#[test]
fn hidden_window_blocks_without_timeout() {
    let t0 = Instant::now();
    let mut s = StatsSchedule::new();
    assert_eq!(s.set_any_active(true, t0), StatsAction::Nothing);
    assert_eq!(s.wait(t0), None);
}

#[test]
fn visible_without_active_vm_never_ticks() {
    let t0 = Instant::now();
    let mut s = StatsSchedule::new();
    assert_eq!(s.set_visible(true, t0), StatsAction::Nothing);
    assert_eq!(s.wait(t0), None);
    assert!(!s.take_due(t0 + Duration::from_secs(5)));
}

#[test]
fn becoming_wanted_samples_now_then_every_second() {
    let t0 = Instant::now();
    let mut s = StatsSchedule::new();
    s.set_visible(true, t0);
    assert_eq!(s.set_any_active(true, t0), StatsAction::SampleNow);
    assert!(!s.take_due(t0 + Duration::from_millis(999)));
    assert!(s.take_due(t0 + Duration::from_secs(1)));
    assert!(!s.take_due(t0 + Duration::from_millis(1500)));
    assert_eq!(s.wait(t0 + Duration::from_millis(1500)), Some(Duration::from_millis(500)));
}

#[test]
fn last_active_vm_stopping_clears_stats() {
    let t0 = Instant::now();
    let mut s = StatsSchedule::new();
    s.set_visible(true, t0);
    s.set_any_active(true, t0);
    assert_eq!(s.set_any_active(false, t0), StatsAction::Clear);
    assert_eq!(s.wait(t0), None);
}

#[test]
fn hiding_window_keeps_stats() {
    let t0 = Instant::now();
    let mut s = StatsSchedule::new();
    s.set_visible(true, t0);
    s.set_any_active(true, t0);
    assert_eq!(s.set_visible(false, t0), StatsAction::Nothing);
    assert_eq!(s.wait(t0), None);
}

#[test]
fn showing_window_with_active_vm_samples_now() {
    let t0 = Instant::now();
    let mut s = StatsSchedule::new();
    s.set_any_active(true, t0);
    assert_eq!(s.set_visible(true, t0), StatsAction::SampleNow);
}
```

- [ ] **Step 2: Run them and watch them fail**

Run: `cargo test -p vmui-core stats_schedule`
Expected: compile error, `StatsSchedule` not found.

- [ ] **Step 3: Implement `StatsSchedule` and use it in the worker loop**

Move `STATS_INTERVAL` into `stats_schedule.rs`. In `worker.rs`:
- Replace `stats_visible` / `next_stats_at` with a `StatsSchedule`.
- Block with `cmd_rx.recv()` when `wait` is `None`, else `recv_timeout`.
- After every `collect_vm_summaries` result (the initial one and the one after lifecycle signals), call `set_any_active(list.iter().any(|v| v.state.is_active()), now)`.
- Act on the returned `StatsAction`:
  - `SampleNow`: sample and send `StatsUpdated`.
  - `Clear`: reset `stats_tracker = StatsTracker::default()` and send `StatsUpdated(HashMap::new())`.
- At the loop's end, sample when `take_due(now)`.

- [ ] **Step 4: Run all core tests**

Run: `cargo test -p vmui-core`
Expected: all pass (60 before plus 6 new).

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/libvirt/stats_schedule.rs crates/core/src/libvirt/mod.rs crates/core/src/libvirt/worker.rs
git commit -m "core: pause the 1 Hz stats tick while no VM is active; clear stats when the last one stops"
```

### Task 5: Logo through GTK's own PNG loader

**Files:**
- Modify: `crates/app/src/logo.rs`

**Interfaces:**
- Produces: `pub(crate) fn downscale_square_rgba(src: &[u8], src_size: u32, src_stride: usize, dst: u32) -> Option<Vec<u8>>`. Area-average box filter on premultiplied RGBA8, with rounding. Returns `None` when `src` is shorter than `src_stride * src_size`, `src_stride < src_size * 4`, either size is 0, or `dst > src_size`. `logo_image(pixel_size: i32) -> Image` keeps its signature.

- [ ] **Step 1: Write the failing tests in `logo.rs`**

```rust
#[test]
fn downscale_averages_each_block() {
    let src = [0, 0, 0, 0, 4, 8, 12, 16, 8, 16, 24, 32, 12, 24, 36, 48];
    assert_eq!(downscale_square_rgba(&src, 2, 8, 1), Some(vec![6, 12, 18, 24]));
}

#[test]
fn downscale_keeps_uniform_color_at_non_integer_ratio() {
    let src: Vec<u8> = [10u8, 20, 30, 255].repeat(9);
    assert_eq!(downscale_square_rgba(&src, 3, 12, 2), Some([10u8, 20, 30, 255].repeat(4)));
}

#[test]
fn downscale_rejects_short_input() {
    assert_eq!(downscale_square_rgba(&[0u8; 15], 2, 8, 1), None);
}
```

- [ ] **Step 2: Run them and watch them fail**

Run: `cargo test -p vmui-app downscale`
Expected: compile error, `downscale_square_rgba` not found.

- [ ] **Step 3: Implement**

- Decode once per thread (`thread_local!` + `OnceCell`) with `gdk::Texture::from_bytes(&glib::Bytes::from_static(VKING_LOGO_PNG))`.
- Download the pixels with `gdk::TextureDownloader` in `MemoryFormat::R8g8b8a8Premultiplied`.
- `logo_image` downscales to `render_px` (unchanged formula) and builds a `gdk::MemoryTexture` in the same format.
- Keep the `computer-symbolic` fallback for any failure.
- Remove the `gdk_pixbuf` import and update the module doc comment.

- [ ] **Step 4: Run the tests and check for the helper process**

Run: `cargo test -p vmui-app && cargo build --release --bin vking && (./target/release/vking --uri test:///default >/dev/null 2>&1 & P=$!; sleep 3; pgrep -P $P -a || echo "no child processes"; kill $P)`
Expected: tests pass; `no child processes` (before: `bwrap ... glycin-image-rs`). Check the logo once by eye in a screenshot of the window header.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/logo.rs
git commit -m "app: decode the logo with GTK's PNG loader (no sandboxed helper process)"
```

### Task 6: Build screen textures once per drawn frame

**Files:**
- Modify: `crates/display/src/paintable.rs`

**Interfaces:**
- Produces (crate-private) `LazyFrame<T>`:
  - `LazyFrame::ready(value: T) -> Self`: clean.
  - `mark_dirty(&mut self)`
  - `current(&mut self, build: impl FnOnce() -> Result<T, String>) -> Option<&T>`: builds only when dirty. On `Err`, it logs once, keeps the previous value and clears the dirty flag.
- `ShmState.texture` and `CopyState.texture` become `LazyFrame<gdk::Texture>`. Helpers `build_shm_texture(..) -> Result<gdk::Texture, String>` and `build_copy_texture(..) -> Result<gdk::Texture, String>` hold the code that `update_shm` / `update_copy` run today (validation, SHM read, `MemoryTexture`).

- [ ] **Step 1: Write the failing tests in the existing `tests` module**

```rust
#[test]
fn several_updates_build_once() {
    let builds = Cell::new(0);
    let mut f = LazyFrame::ready(0);
    f.mark_dirty();
    f.mark_dirty();
    f.mark_dirty();
    let build = || { builds.set(builds.get() + 1); Ok(7) };
    assert_eq!(f.current(build), Some(&7));
    assert_eq!(f.current(|| -> Result<i32, String> { panic!("rebuilt a clean frame") }), Some(&7));
    assert_eq!(builds.get(), 1);
}

#[test]
fn ready_frame_is_not_rebuilt_until_marked_dirty() {
    let mut f = LazyFrame::ready(1);
    assert_eq!(f.current(|| -> Result<i32, String> { panic!("rebuilt a clean frame") }), Some(&1));
}

#[test]
fn failed_build_keeps_previous_frame_until_next_update() {
    let mut f = LazyFrame::ready(1);
    f.mark_dirty();
    assert_eq!(f.current(|| Err("shm read failed".to_string())), Some(&1));
    assert_eq!(f.current(|| -> Result<i32, String> { panic!("retried without an update") }), Some(&1));
}
```

- [ ] **Step 2: Run them and watch them fail**

Run: `cargo test -p vmui-display`
Expected: compile error, `LazyFrame` not found.

- [ ] **Step 3: Implement**

- `update_shm` / `update_copy` keep the `frames_in_window` count. `update_copy` keeps writing the damage rectangle into `pixels` with the same bounds checks. Both call `texture.mark_dirty()` and `invalidate_contents()`, with no full-frame copy and no texture build.
- `snapshot`'s `Shm` and `Copy` arms call `texture.current(|| build_…(..))` and append the result as today.
- `set_shm_scanout` / `set_copy_scanout` keep building eagerly (their validation depends on it) and store `LazyFrame::ready(tex)`.

- [ ] **Step 4: Run all display tests**

Run: `cargo test -p vmui-display`
Expected: all pass (9 before plus 3 new).

- [ ] **Step 5: Commit**

```bash
git add crates/display/src/paintable.rs
git commit -m "display: build SHM/VNC screen textures once per drawn frame, not once per update"
```

### Task 7: Docs, version, final measurement

**Files:**
- Modify: `docs/ARCHITECTURE.md` (stats tick only while visible and a VM is active; textures built per drawn frame; idle benchmark)
- Modify: `Cargo.toml` (`0.3.0` → `0.3.1`), `Cargo.lock` (from the build)

- [ ] **Step 1: Update the docs and bump the version**

- [ ] **Step 2: Run the CI gates and the benchmarks**

Run: `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --release --bin vking && ./target/release/vking --version && for i in 1 2 3; do ./target/release/vking --uri test:///default --bench-idle | grep BENCH; ./target/release/vking --uri test:///default --bench-startup | grep BENCH; done`
Expected: all gates pass; `VKing 0.3.1`; `idle_cpu_percent` under 0.5 in every run; `startup_ms` within the 103–307 ms baseline range.

- [ ] **Step 3: Commit**

```bash
git add docs/ARCHITECTURE.md Cargo.toml Cargo.lock
git commit -m "release: v0.3.1 (idle CPU <before>% -> <after>%, no logo helper process)"
```
