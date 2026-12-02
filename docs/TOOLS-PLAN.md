# Tools plan

Eight tools for Files, built one at a time. Each tool is committed and pushed to `main` when it works, and the
**Progress** section below is updated at the same time. If a session stops (for example at a usage limit), the
next session starts at the first unchecked step.

## How to continue (any PC)

1. `git switch main` and `git pull`
2. Open this file and find the first unchecked box under **Progress**
3. Build and run: `cargo build --release`, then `target\release\files.exe`
4. Before stopping: tick the boxes you finished, write one line under **Where we stopped**, commit and push

On the work PC, build from `C:\Projekter\Files`. The `F:` copy sits on an external USB disk that dropped out
during heavy builds.

## Order and why

| # | Tool | Why this position | Estimate |
|---|---|---|---|
| 0 | Tools hub | Every tool needs a place to live: a Tools button, menu entries and a shared tool window | 1 h |
| 1 | Hash check | Smallest, useful right away; its hashing code is reused by 6 and 7 | 2–3 h |
| 2 | Folder size map | Most requested after hash; its folder scanner is reused by 6 | 4–6 h |
| 3 | Image converter | Self-contained; only needs the image crate | 3–4 h |
| 4 | Who is locking this file? | Small, uses one Windows API, often needed | 2–3 h |
| 5 | Bulk rename | Pure preview logic plus one safe rename command | 3 h |
| 6 | Duplicate finder | Reuses the scanner (2) and hashing (1) | 3–4 h |
| 7 | Folder compare | Builds on split view and hashing (1) | 4–5 h |
| 8 | Permissions | Read-only, small | 2 h |

Total: roughly 25–30 hours.

## Shared design (tool 0)

- **Where tools open:** a large overlay window, the same size and style as Settings (`.tool` panel with a header,
  a body and a footer for buttons). One tool is open at a time. Esc or ✕ closes it.
- **How to reach them:**
  - a Tools button in the toolbar (next to the split button) opens a menu of all tools
  - the command palette (Ctrl+K) lists every tool
  - right-click entries where they make sense: a file gets "Check hash", "Who is using this file?",
    "Permissions"; images get "Convert image"; folders get "Folder size map", "Find duplicates",
    "Compare with other pane"; several selected files get "Rename all"
- **Long jobs** (scans, hashing big files, batch conversions) run on a Rust worker thread. They report
  progress through a Tauri event `tool-progress` `{job, done, total, label}` and can be cancelled with
  `tool_cancel(job)`. Rust keeps a map of job id → `AtomicBool` cancel flag (`src/tools/jobs.rs`).
- **Code layout:** Rust tools go in `src/tools/` (one file per tool: `hash.rs`, `sizemap.rs`, `image.rs`,
  `locks.rs`, `rename.rs`, `dupes.rs`, `compare.rs`, `acl.rs`), registered in `main.rs`. UI code goes in a
  `/* ---------- Tools ---------- */` section of `ui/index.html`.
- **Saved identities:** tools run as your own Windows account in the first version. In a tab that uses a saved
  identity, tools show "isn't available in a tab that uses a saved identity" (same as Terminal today).
- **Testing:** Rust unit tests for the logic (`cargo test`), plus a browser check of the UI against the fake
  backend in the scratchpad (`shim.js`), plus a release build.

## The tools

### 1. Hash check
- **Does:** computes SHA-256 (default), SHA-1, MD5 and SHA-512 for a file, with progress for big files. A box
  takes the expected hash (paste from the vendor's site); the result shows ✅ Matches or ❌ Doesn't match. A
  second mode compares two files. A Signature section shows whether an .exe/.msi/.dll is signed, by whom, and if
  the signature is valid.
- **Rust:** crates `sha2`, `sha1`, `md-5`. Command `hash_file(path, algos) -> {algo: hex}` streams the file in
  1 MB chunks and reports progress. Signature: run `Get-AuthenticodeSignature` in a hidden PowerShell and return
  status + signer subject (simple and reliable; a native WinVerifyTrust version can come later).
- **Done when:** the SHA-256 of a known file matches `Get-FileHash`; a wrong hash shows ❌; a signed Windows
  .exe shows its signer.

### 2. Folder size map
- **Does:** scans a folder or drive in the background and shows its subfolders and files biggest first, with a
  size bar, size, % of parent, file count and modified date. Click a folder to go down, breadcrumb to go up.
  Filters: largest files anywhere, files older than N days. Actions: open in Files, Recycle Bin.
- **Rust:** `sizemap_scan(path) -> job` walks the tree on a worker thread (skips reparse points, counts access
  errors) and keeps the result tree in memory. `sizemap_children(job, path)` returns one level at a time, so the
  UI never receives a huge tree. `sizemap_top_files(job, n)` for the largest-files view.
- **Done when:** totals match Explorer's Properties within rounding for a test folder; a 100k-file folder scans
  without freezing the window and can be cancelled.

### 3. Image converter
- **Does:** converts one or many images between PNG, JPG, WebP, BMP, GIF, ICO and TIFF. Options: output format,
  JPG quality, resize (longest side in px or %), output folder (same folder or chosen), overwrite or add a
  number. Shows a result list with sizes before and after.
- **Rust:** crate `image` with those formats. `image_convert(files, options) -> job` with progress. WebP is
  written lossless (the image crate has no lossy WebP encoder). HEIC/HEIF input needs Windows' own codec (WIC);
  that is a follow-up, not in the first version.
- **Done when:** PNG→JPG, JPG→WebP, PNG→ICO and a 20-file batch all produce files that open in Photos.

### 4. Who is locking this file?
- **Does:** for a file (or folder), lists the programs that have it open: name, PID, and its path. Buttons:
  "Show in Task Manager" and "End program" (asks first, names the program, warns about unsaved work).
- **Rust:** Windows Restart Manager (`RmStartSession`, `RmRegisterResources`, `RmGetList`) via the
  `Win32_System_RestartManager` feature; ending a process uses `TerminateProcess` only after the UI confirms.
- **Done when:** a text file open in another program with an exclusive lock lists that program.

### 5. Bulk rename
- **Does:** renames all selected items at once. Rules that can be combined: find/replace (with optional regex),
  add text before/after, change case, number (start, step, digits), add date (modified or today). A live
  preview table shows old → new name and marks problems (empty name, invalid characters, duplicates).
- **Rust:** `rename_many(pairs)` checks everything first, then renames in two phases through temporary names so
  swaps like `a→b, b→a` work; if anything fails it rolls back the renames already done.
- **Done when:** 50 files renamed with numbering; a swap works; an invalid name is blocked in the preview.

### 6. Duplicate finder
- **Does:** finds identical files under a folder. Groups by size, then by a hash of the first 64 KB, then by a
  full hash. Shows groups with total wasted space; quick selections ("keep newest", "keep oldest", "keep in
  folder X"); selected copies go to the Recycle Bin.
- **Rust:** `dupes_scan(path, min_size) -> job` reusing the walker from tool 2 and hashing from tool 1.
- **Done when:** a test folder with known duplicates finds exactly those, and nothing is deleted without a click.

### 7. Folder compare
- **Does:** compares two folders, by default the left and right panes of split view. Shows items only on the
  left, only on the right, different (size/date, or content with "compare content"), and the same. Actions:
  copy selected differences left→right or right→left; open both folders.
- **Rust:** `compare_folders(left, right, recursive, by_content) -> job` returning a flat list of differences.
- **Done when:** a test pair with each kind of difference is classified correctly and copying the differences
  makes the folders equal.

### 8. Permissions
- **Does:** shows owner and access rules for a file or folder: who, allow/deny, rights (Read, Write, Modify,
  Full control) and whether it is inherited. Read-only in the first version, with a button to open Windows'
  own Security tab.
- **Rust:** run `Get-Acl` in a hidden PowerShell and return JSON (owner + access rules).
- **Done when:** the list matches the Security tab in Explorer for a test folder.

## Progress

- [x] 0. Tools hub
- [x] 1. Hash check
- [x] 2. Folder size map
- [x] 3. Image converter
- [x] 4. Who is locking this file?
- [x] 5. Bulk rename
- [x] 6. Duplicate finder
- [x] 7. Folder compare
- [x] 8. Permissions

## Where we stopped

- 2026-12-02: plan written. Next: tool 0 (Tools hub).
- 2026-12-02: tools 0 and 1 done. Tools button (wrench) in the toolbar, Tools entries in the command palette,
  right-click → Tools submenu, shared tool window (`toolWindow`), job progress/cancel (`src/tools/jobs.rs`,
  `runJob` in the UI). Hash check: SHA-256/SHA-1/MD5/SHA-512, expected-hash match, compare two files, Authenticode
  signature via PowerShell. Tested with `cargo test` and in the browser against the fake backend; not yet
  clicked through in the real app. Next: tool 2 (Folder size map).
- 2026-12-02: tool 2 done (`src/tools/sizemap.rs`). Scan keeps folder totals in memory per job; the window asks
  one level at a time; top 500 largest files with an age filter; Recycle Bin from the list updates the totals.
  Totals match PowerShell exactly on `C:\Windows\System32\drivers`; `C:\Program Files` (30k files) scans in
  1.6 s in a debug build. `files.exe --sizemap-test <path>` prints totals for checking. Next: tool 3 (Image
  converter).
- 2026-12-02: tool 3 done (`src/tools/image.rs`). PNG/JPG/WebP (lossless)/BMP/GIF/ICO/TIFF, JPG quality,
  resize by longest side or percent (never enlarges; ICO capped at 256 px), save next to each image or in a chosen
  folder, keep both or replace. JPG puts transparency on white. Unit test converts a PNG to every format and back.
  Right-click images → Tools → Convert. Not done: HEIC input (needs Windows' WIC codec). Next: tool 4 (Who is
  locking this file?).
- 2026-12-02: tool 4 done (`src/tools/locks.rs`). Restart Manager lists programs holding a file (or up to 5000
  files in a folder) with name, kind, PID and exe path. "End program" needs two clicks and only ends the process
  if its start time still matches; Windows-critical processes and Files itself can't be ended. Unit test locks a
  file from the test process and finds it. Next: tool 5 (Bulk rename).
- 2026-12-02: tool 5 done (`src/tools/rename.rs`, "Rename many" in the UI). Find/replace (plain or regex, case
  option), text before/after, letter case, numbering (before/after/instead, start, digits), modified date, keep or
  change extensions. Live preview flags empty, invalid, reserved, duplicate and already-used names and blocks the
  button. Rust renames through temporary names (swaps and case-only changes work) and rolls back on any failure.
  Next: tool 6 (Duplicate finder).
- 2026-12-02: tool 6 done (`src/tools/dupes.rs`). Size → SHA-256 of first 64 KB → full SHA-256; minimum size
  filter; groups sorted by space freed; "keep newest/oldest" quick picks; can never select every copy in a group;
  selected copies go to the Recycle Bin. Unit test includes a same-size, same-start file that differs at the end.
  Next: tool 7 (Folder compare).
- 2026-12-02: tool 7 done (`src/tools/compare.rs`). Defaults to the two split-view panes. Only-left / only-right
  / different (size+date, or exact content) / same, as filter chips; copies selected items to either side; a file
  that gets replaced goes to the Recycle Bin first (tests delete instead). Also in the split menu ("Compare the two
  panes") and on folders (Tools → "Compare with…"). Next: tool 8 (Permissions).
- 2026-12-02: tool 8 done (`src/tools/acl.rs`). Owner, whether it inherits from its parent, and each rule in
  plain words (who, allow/deny, rights like "Modify" or "Read & execute" — including generic rights given as
  numbers — what it applies to, set here or from the parent). "Change in Windows…" opens Properties → Security.
  **All eight tools are done.** Still open across all tools: a click-through in the real app (every tool was
  tested with `cargo test` and in the browser against the fake backend, but the work PC's screen was locked), HEIC
  input for the image converter, and tools inside saved-identity tabs.
- 2026-12-02: real-app click-through of all eight tools done (release build, driven through the WebView2 debug
  port while the screen was locked). Results match Get-FileHash / Get-Acl / PowerShell totals. Bugs found and
  fixed: "End program" always said "already closed" (the 18-digit start time lost precision as a JavaScript
  number; now sent as text, with a test that ends a real PowerShell process); Rename many applied UPPER/lower case
  before adding prefix and numbers (now applies to the whole new name); Permissions showed broken Danish letters
  ("BEGR?NSEDE": PowerShell output is now UTF-8) and a raw multi-line PowerShell error for a missing path (now one
  plain sentence). Still open: HEIC input, tools inside saved-identity tabs, lossy WebP (the image crate only writes
  lossless WebP, so WebP files can come out larger than the JPGs they came from).
- 2026-12-02: Robocopy copy/move (`src/tools/robocopy.rs`, `openRobocopy` and `askCopyMethod` in the UI). Copy,
  paste and drag ask "normal or Robocopy?" (Enter / R / Esc; "remember my choice"; Settings → Copy and move:
  Ask / Normal / Robocopy). Tabs with a saved identity always copy the normal way. The Robocopy window has
  Simple (copy/move, subfolders, mirror, don't overwrite newer) and Advanced (threads, retries, wait,
  permissions, folder dates, skip files/folders, restartable, test only, log file) and shows the exact command.
  Folders go to `dest\<name>`, files are grouped per folder; output is read in the OEM code page and parsed
  without relying on Windows' language. Mirror needs a second click and can't be combined with move. Tested in
  the real app (prompt, test run, real copy with æøå and an exclusion, mirror guard, normal copy, Esc) and with
  `cargo test`. The Browse buttons (Windows' folder picker) were confirmed working by the user.
