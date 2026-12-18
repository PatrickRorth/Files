# Features plan (round 2)

Thirteen features for Files, built one at a time in the order below. Each feature is committed and pushed to
`main` when it works, and **Progress** is updated at the same time. If a session stops (for example at a usage
limit), the next session starts at the first unchecked box.

## How to continue (any PC)

1. `git switch main` and `git pull`
2. Open this file and find the first unchecked box under **Progress**
3. Build and run: `cargo build --release`, then `target\release\files.exe`
4. Before stopping: tick what you finished, write one line under **Where we stopped**, commit and push

On the work PC, build from `C:\Projekter\Files` (the `F:` USB disk drops out during heavy builds).
For testing while the screen is locked: start Files with
`$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS="--remote-debugging-port=9333"` and drive it over CDP
(see the scratchpad `cdp.mjs` pattern in docs/TOOLS-PLAN.md's log).

## Order and why

| # | Feature | Why this position | Estimate |
|---|---|---|---|
| 1 | Files replaces File Explorer | Asked for explicitly; needs "open this path" + one running Files, which later features reuse | 4–5 h |
| 2 | Copy queue and conflicts | Every copy, move, extract and Robocopy run goes through it afterwards | 5 h |
| 3 | Undo (Ctrl+Z) | Builds on the queue's record of what was copied, moved or renamed | 3 h |
| 4 | Quick look (Space) | Self-contained, used all day | 3 h |
| 5 | ZIP as a folder | Uses the queue for extracting and compressing | 4 h |
| 6 | Saved Robocopy jobs and schedules | Builds on the Robocopy window | 3–4 h |
| 7 | Network: servers and shares | Uses saved identities | 3 h |
| 8 | Search inside files | Reuses the search UI | 3 h |
| 9 | Delete the undeletable | Uses the lock finder and long-path handling | 2 h |
| 10 | Terminal as administrator / as an identity | Small, uses the broker | 1–2 h |
| 11 | Attributes and dates for many files | Small, pure Rust | 2 h |
| 12 | Workspaces | Saved sets of tabs and split views | 2 h |
| 13 | Git status | Badges in folders that are Git repositories | 3 h |

Total: roughly 40–45 hours.

## Design per feature

### 1. Files replaces File Explorer
- **Opening a path:** `files.exe "C:\some folder"` opens that folder; `files.exe /select,"C:\x\file.txt"` opens
  the folder with the file selected (same as `explorer.exe /select,`).
- **One Files:** a second start hands its path to the running Files (new tab in the last active window) and
  exits. Use `tauri-plugin-single-instance`.
- **Settings → Default file manager:** a switch "Open folders in Files instead of File Explorer". On: writes
  per-user registry keys (HKCU, no admin):
  - `HKCU\Software\Classes\Folder\shell\open\command` and `Directory\shell\open\command` →
    `"<path>\files.exe" "%1"` (remove `DelegateExecute` there)
  - `HKCU\Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command` → Files,
    so Win+E opens Files
  - Before writing, Files saves what was there to its app data, so Off restores it exactly
- **Never strand the person:** Files hands anything it can't show back to `explorer.exe` with the original
  arguments: Control Panel, `shell:` and `::{CLSID}` paths, libraries, search-ms, phones. Settings shows a
  "Restore File Explorer" button, and `docs/restore-explorer.reg` undoes it by double-click.
- **Done when:** with the switch on, double-clicking a folder on the desktop, Win+E, "Open folder" from a
  browser download, and `explorer C:\Windows` all open Files; Control Panel still opens; switch off restores
  File Explorer.

### 2. Copy queue and conflicts
- All copy/move (normal and Robocopy) run as queue jobs in Rust; a panel above the status bar shows each job
  with progress, speed, time left, Pause / Resume / Stop. Several jobs run one after another per drive.
- **Name conflicts** ask: Replace, Skip, Keep both (adds a number), with "do this for all"; shows both
  files' size and date. Replaced files go to the Recycle Bin.
- Errors don't stop the job: the job ends with "3 items couldn't be copied" and a list.
- **Done when:** copying 10 000 small files and one 5 GB file shows sensible speed and time left, pause works,
  conflicts ask once per choice, and the Robocopy window reports into the same panel.

### 3. Undo (Ctrl+Z)
- Keeps the last 50 actions in this session: rename (also "Rename many"), move, copy (undo = to Recycle Bin),
  new folder/file, move to Recycle Bin (undo = restore). Ctrl+Y redoes. Permanent deletes can't be undone and
  say so.
- **Done when:** each action type can be undone and redone, and undo refuses safely if the file changed since.

### 4. Quick look (Space)
- Space opens a large preview over the window: images (zoom), PDF, text/code, video/audio, folders (contents
  and size). Arrows move to the next item, Space or Esc closes. Uses the existing preview code.
- **Done when:** browsing a folder of mixed files with Space and arrows feels instant.

### 5. ZIP as a folder
- .zip opens like a folder (read-only browsing, preview, drag out = extract). Right-click: "Extract here",
  "Extract to <name>\", "Compress to .zip". 7z/rar/tar through 7-Zip if `7z.exe` is installed (found in
  Program Files or PATH), otherwise those show a hint. Rust crate `zip`.
- **Done when:** a zip with folders, æøå names and a big file can be browsed, extracted and created, with progress
  in the queue.

### 6. Saved Robocopy jobs and schedules
- "Save as job" in the Robocopy window (name + all options). Tools → Robocopy jobs lists them: Run, Edit,
  Duplicate, Delete, last run result.
- "Run on a schedule": daily/weekly/at logon via Windows Task Scheduler (`schtasks`), running
  `files.exe --robocopy-job <id>` hidden, writing a log. The list shows the next run and the last result.
- **Done when:** a saved job runs from the list and on a schedule while Files is closed, and its log appears.

### 7. Network: servers and shares
- Typing `\\server` shows its shares as folders (NetShareEnum), also through a saved identity.
- Sidebar "Network" lists servers you've used; right-click: map as a drive letter (with identity, optional
  "reconnect at sign-in"), disconnect.
- **Done when:** browsing `\\server`, opening a share as an identity, and mapping/unmapping a drive work.

### 8. Search inside files
- The search box gets a "Search in file contents" switch, plus filters: type (text, documents, logs, scripts),
  size, modified date. Rust walks the folder and reads text files (skips binaries and files over a size limit),
  streaming results with the matching line.
- **Done when:** finding a word in 20 000 log/script files returns results while it searches and can be stopped.

### 9. Delete the undeletable
- For items that won't delete: long paths (over 260 characters, using `\\?\` paths), read-only/system
  attributes, names ending in a dot or space, and locked files (offers "Who is using this file?").
- **Done when:** a test folder with each of those cases can be removed from Files.

### 10. Terminal as administrator / as an identity
- Right-click a folder: "Open Terminal as administrator" (UAC prompt), and in an identity tab "Open PowerShell
  as <identity>" through the broker.
- **Done when:** both open in the right folder as the right account.

### 11. Attributes and dates for many files
- Tools → "Attributes and dates": read-only, hidden, archive, plus created/modified dates (set to a value, or
  to each file's EXIF date for photos), with a preview like Rename many.
- **Done when:** changes apply to 1 000 files and can be undone (feature 3).

### 12. Workspaces
- Save the open tabs, split views and identities as a named workspace; open or switch from the palette and the
  tab bar menu.
- **Done when:** saving, opening and deleting workspaces works across restarts.

### 13. Git status
- In a Git repository: small badges on changed/new/ignored files and folders, and the branch name in the
  location header. Uses `git status --porcelain` (if Git is installed), refreshed when files change.
- **Done when:** the badges match `git status` in a test repository and update after an edit.

## Progress

- [x] 1. Files replaces File Explorer
- [x] 2. Copy queue and conflicts
- [x] 3. Undo (Ctrl+Z)
- [x] 4. Quick look (Space)
- [x] 5. ZIP as a folder
- [x] 6. Saved Robocopy jobs and schedules
- [x] 7. Network: servers and shares
- [x] 8. Search inside files
- [x] 9. Delete the undeletable
- [x] 10. Terminal as administrator / as an identity
- [x] 11. Attributes and dates for many files
- [x] 12. Workspaces
- [x] 13. Git status

## Where we stopped

- 2026-12-02: plan written. Next: feature 1 (Files replaces File Explorer).
- 2026-12-02: feature 1 done (`src/default_fm.rs`). `files.exe <folder>`, `/select,<file>` and relative paths open
  tabs; a second start hands its request to the running Files (`tauri-plugin-single-instance`; "New window"
  passes `--new-window` to stay its own process). Control Panel, `shell:` and unknown paths go to explorer.exe.
  Settings → Default file manager switches HKCU `Directory`/`Drive` default verb `openinfiles` and Win+E
  (CLSID {52205fd8…} opennewwindow) to Files, backing up what was there under `HKCU\Software\Files`; off restores
  it exactly (checked on this PC: WizTree entries untouched, keys removed). "Open in File Explorer" now always
  starts explorer.exe. `docs/restore-explorer.reg` undoes it by hand. Tested: path, /select, hand-off to the running
  Files, Control Panel to Explorer, `start "" <folder>` (= double-click) opens Files, `explorer.exe <folder>` still
  opens Explorer (so programs that run explorer.exe directly, and "Show in folder" in browsers, keep using
  Explorer — Windows doesn't route those through the folder verb). Not tested: Win+E (the simulated key didn't
  reach the locked desktop). Next: feature 2 (Copy queue and conflicts).
- 2026-12-02: feature 2 done (`src/queue.rs` + the queue panel in `ui/index.html`). Normal copy/move from paste,
  drag and F7/F8 goes to `queue_add`; one worker thread runs jobs in order, copies with CopyFileExW (progress,
  pause, stop; a half-copied file is deleted), moves by rename or copy+delete. Conflicts wait for
  `queue_resolve` (Replace → Recycle Bin, Skip, Keep both → "name (2)", optional for all); folders merge. Errors are
  collected (first 100) and shown at the end. The Robocopy window reports into the same panel and keeps running if
  closed (a toast gives the result). Saved-identity tabs still use the old broker path (no queue yet). Tested in the
  real app: 303 files / 1.47 GB copy, Replace, Keep-both-for-all, pause, stop, move, Robocopy with window closed.
  Not tested: 10 000 files (300 tested), two drives in parallel (jobs run one after another for now).
  Next: feature 3 (Undo).
- 2026-12-07: feature 3 done (undo stack in `ui/index.html`, "Undo and redo" section). Ctrl+Z / Ctrl+Y (also
  Ctrl+Shift+Z and the palette) undo the last 50 changes in a window: rename and Rename many (rename back via
  `tool_rename_many`), new folder/file (to the Recycle Bin and back), Recycle Bin moves (restored), copies and
  duplicates (copies to the Recycle Bin, replaced files brought back), moves (`move_back` in Rust). Undo uses the exact
  Recycle Bin entries it made (`trash_items_ids`), because the bin's delete times are whole seconds. The queue now
  reports `merged` (items that went into an existing folder, left alone by undo) and `replaced`. Before each step
  it checks the items are still there with the same size and date, otherwise it refuses. Permanent deletes say they
  can't be undone. Saved-identity tabs and Robocopy runs aren't recorded. Tested in the real app: each type undone
  and redone, copy with Replace, a file changed from outside (refused), permanent delete. Next: feature 4 (Quick look).
- 2026-12-07: feature 4 done ("Quick look" section in `ui/index.html`, no Rust changes). Space opens a large
  preview over the window: images (wheel zooms around the pointer, click zooms in, drag pans, double-click fits),
  PDF (WebView2's viewer), text and code (first 64 KB), video and audio (autoplay), folders and drives (contents,
  size via `folder_size`), other files (big icon/thumbnail). Arrow keys and the side buttons move through the
  folder's items with the selection following; neighbour images are preloaded; Enter or "Open" opens; Space, Esc or
  a click outside closes. Also in the palette. Tested in the real app on a folder with a subfolder, two images, code,
  Markdown and a PDF. Known: after clicking inside a PDF, keys go to the PDF viewer, so use the close button.
  Also fixed today: details-view columns now fit split panes, and each pane keeps its own view.
  Next: feature 5 (ZIP as a folder).
- 2026-12-07: feature 5 done (`src/archive.rs`, `src/queue/archive_jobs.rs`, "ZIP" helpers in `ui/index.html`).
  A .zip opens like a folder (double-click, Enter or a typed path), read-only: new, paste, rename and delete are
  refused with a hint. Paths inside are normal paths (`C:\x\a.zip\sub\f.txt`); list, stat and text preview read
  the ZIP; opening or Quick-looking media extracts to %TEMP%\Files-zip first. Copying out of a ZIP (paste, drag,
  F5) is an extract job. Right-click: Extract here, Extract to “name\”, Compress to “x.zip”, all in the copy
  queue with progress, conflicts and Stop. 7z/rar/tar etc. go through 7-Zip if installed, else Windows' tar.
  Names: UTF-8 or the OEM code page (old Windows ZIPs), so æøå work. Tested with unit tests (æøå, 3 MB file,
  subfolder extract, skip-all) and in the real app (compress, browse, Quick look text and image, extract, 7z).
  Next: feature 6 (saved Robocopy jobs and schedules).
- 2026-12-07: feature 6 done (`src/tools/robojobs.rs`, "Saved Robocopy jobs" in `ui/index.html`). Save as job in
  the Robocopy window stores name + options in %LOCALAPPDATA%/Files/robocopy-jobs.json. Tools → Robocopy jobs:
  Run now (progress, Stop, also in the queue panel), Edit, Duplicate, Schedule, Open log, Delete (click twice;
  Mirror runs also need a second click). Schedules are Task Scheduler tasks "Files Robocopy <id>" in the root
  folder (daily, weekly, at sign-in) running `files.exe --robocopy-job <id>` with no window; each run appends to
  its log (robocopy-logs/<id>.txt unless the job has its own) and saves its result. If Windows refuses to create
  the task (some PCs only allow administrators), Files asks once via UAC; the task still runs as you. Robocopy
  logs are now Unicode (/UNILOG+ with a UTF-16 mark), so æøå show in logs. Tested in the real app: save, run,
  edit, duplicate, delete, and the headless run with Files closed. Task Scheduler registration (via PowerShell
  Register-ScheduledTask: you as user, signed-in only, no password, runs on battery) works with the UAC click,
  and the task fires on time. The test session's sandbox hid the jobs file from the task, so a full scheduled
  copy is still to be seen with a normally started Files. A failed scheduled run writes its reason into its log.
  Next: feature 7 (network: servers and shares).
- 2026-12-07: feature 7 done (`src/network.rs`, "Network" helpers in `ui/index.html`). Typing `\\server` lists
  its disk shares as folders (NetShareEnum; admin shares like C$ count as hidden items), also in a tab with a
  saved identity because listing goes through the same `list_dir` op. Up from `\\server\share` goes to
  `\\server`; crumbs read "server > share > …"; shares can't be cut, renamed or deleted, and nothing can be
  created at `\\server`. Sidebar "Network" lists servers you've opened plus "Connect to a server…"; right-click
  a server: open, new tab, Open as <identity>, remove. Right-click a share: Map as drive letter… (free letter,
  as you or an identity, reconnect at sign-in). Mapped drives show as "share (\\server) (Z:)" and have
  Disconnect. Tested in the real app with \\localhost: listing, browsing C$, Up, mapping Z: and disconnecting.
  Not tested here: an identity (none saved on this PC) and a real NAS.
  Next: feature 8 (search inside files).
- 2026-12-07: feature 8 done (`src/tools/grep.rs`, "Search inside files" in `ui/index.html`). The doc button in
  the search box (or Ctrl+Shift+F) switches to searching inside files; it runs on Enter. Filters: type (all
  text, text and data, Word/Excel/PowerPoint/OpenDocument, logs incl. rotated app.log.1, scripts and code),
  size, modified date, match case. Rust walks the folder with 4 reader threads, reads UTF-8, UTF-16 and ANSI
  (cp1252) text and the text inside .docx/.xlsx/.pptx/.odt, skips binaries and files over 25 MB (60 MB for
  documents) and node_modules/.git; hits stream into the list in batches with the matching line and line number
  under the name, "N matching lines", Stop and a summary. Not in identity tabs. Tested: unit tests (decoding,
  Word XML, 301 streamed hits, scripts filter, cancel) and in the real app on 20 001 files: results while
  searching, 221 hits in 7.5 s cold / 0.4 s warm, scripts filter 120, Stop at 3 854 files, a .docx with æøå.
  Next: feature 9 (delete the undeletable).
- 2026-12-07: feature 9 done (`src/forcedel.rs`, `forceDelete` in `ui/index.html`). Permanent delete now uses
  `\\?\` paths (no 260-character limit; names ending in a dot or space), clears read-only, removes links without
  following them, retries "folder not empty" briefly, and returns what stayed (`delete_force`); the identity
  helper's delete uses the same code. Names ending in a dot or space now show in listings (verbatim stat
  fallback). When the Recycle Bin refuses items, Files says why and offers to delete them permanently. Items
  that stay are listed with the reason, "Who is using this?" for locked files and Try again. Tested: unit test
  with all cases, and in the real app on a folder with a 475-character path, a read-only system file, `dot.`,
  `space ` and a file locked by PowerShell (Who is using this? found it; Try again deleted it once closed).
  Next: feature 10 (terminal as administrator / as an identity).
- 2026-12-07: feature 10 done (`src/terminal.rs`). Folder, background, sidebar and palette menus have "Open
  Terminal as administrator" (ShellExecute runas: Windows Terminal `-d <folder>`, else PowerShell with
  Set-Location; saying No to UAC just shows a note). In a tab with a saved identity "Open in Terminal" becomes
  "Open PowerShell as <identity>": CreateProcessWithLogonW with LOGON_NETCREDENTIALS_ONLY (like runas /netonly
  and the identity tabs: network as the identity, local files as you), title "PowerShell as <name> (<user>)",
  started in the folder. Tested: the identity PowerShell started with logon type 9 (NewCredentials), the right
  folder and title; the admin terminal opened elevated ("Administrator: Windows PowerShell") after UAC. Its
  folder wasn't visible here (screen locked).
  Next: feature 11 (attributes and dates for many files).
- 2026-12-07: feature 11 done (`src/tools/attrs.rs`). Tools → "Attributes and dates" (also right-click →
  Tools): Read-only / Hidden / Archive each Leave / On / Off; Modified and Created each Leave / Set to / When
  the photo was taken (EXIF DateTimeOriginal from JPEG/TIFF/raw, read as local time) / Same as the other.
  Preview table (first 400 rows) shows old → new; Apply sends batches of 500. Dates are set through a handle
  opened with only "write attributes", so read-only files and folders work. Undo/redo through the undo list
  (feature 3) puts back every old attribute and both dates. Tested in the app on 1,000 files (995 .txt + 5
  photos): applied in 0.75 s, photos got their EXIF date, Ctrl+Z restored all 1,000, Ctrl+Y and Ctrl+Z again
  worked. 2 Rust tests (EXIF parsing, setting attributes and dates on a file, a folder and a read-only file).
  Next: feature 12 (Workspaces).
- 2026-12-07: feature 12 done (UI only). Right-click the tab bar: Workspaces list (click to open), Update
  "<current>" with these tabs, Save tabs as workspace…, Delete workspace ▸ (asks first); right-click a tab also
  gives New tab / Close tab / Close other tabs. The palette has Open / Save / Update / Delete workspace. A
  workspace stores the same data as the open tabs on restart (`tabsState()` / `tabsFrom()`, now shared): folders,
  split views and ratio, views, identities. Opening one replaces the open tabs; a missing identity falls back to
  your own account with a note. Kept in localStorage with the other settings. Tested in the app: saved 2 tabs + a
  split, closed the other tabs, reopened (2 tabs, split back), found it in the palette; after a restart it was
  listed and opened, then deleted; after another restart it stayed deleted.
  Next: feature 13 (Git status).
- 2026-12-07: feature 13 done (`src/gitstat.rs`). When a folder has a `.git` in it or above it, Files runs
  `git status --porcelain=v1 -z -b --ignored` (no window, `--no-optional-locks`) after the folder loads: badges
  M changed, A added, U new, ! conflict on files, folders get the strongest status inside them, ignored items are
  faded, and everything inside an untracked folder counts as new. The location bar shows a chip with the branch,
  ↑ahead ↓behind and the number of changed files; click it to go to the top of the repository. It reruns on every
  refresh (folder watcher, F5, coming back to Files), and in the second pane. 3 Rust tests (parsing, subfolders,
  a real temporary repository). Tested in the app on a test repository: the badges matched `git status`
  exactly (changed, staged, new, ignored folder and file, src folder with a changed file); editing a clean file
  and adding a new one updated the badges and the count (4 → 6) within 2.5 s; after a commit in a terminal and
  returning to Files all badges cleared and the chip showed just "main".
  All 13 features are done.
- 2026-12-07: Git badges in column view: the folders above the open one now load their Git status too (once when
  shown, and on every refresh in column view). Tested: GitRepo column showed docs/src M, changed.txt M, new.txt U,
  staged.txt A, ignored faded; the src column showed main.rs M and a new file U.
- 2026-12-07: simple Git window (`src/gitops.rs`), opened from the branch chip, Tools → Git or the palette. Changes
  list (staged / unstaged, tick to stage), diff view, commit (commits everything when nothing is staged; asks for
  name and email once if Git doesn't know them), fetch, pull --ff-only, push (sets upstream the first time),
  switch / create branch, discard (tracked files back to HEAD, new files to the Recycle Bin, click twice), history
  (last 40), git init for a folder outside a repository. 1 Rust test runs the whole flow on a real repository.
  Tested in the app with a local bare remote and a second clone: staged a new file, committed 2 files, committed
  the rest with nothing staged, pushed (now tracks origin/main), created and switched branches, fetched (Pull ↓1)
  and pulled a commit made in the other clone, discarded a changed and a new file, and made a new repository.
- 2026-12-10: extra: encrypted notes (`src/notes.rs`, Tools → Notes). Vault and key only in `H:\Files` (fixed),
  password + key file (Argon2id, HKDF, AES-256-GCM), recovery code, "Remember on this PC" via DPAPI, auto-lock
  after 15 min idle or when `H:` goes away, copy per line, Secret notes masked and cleared from the clipboard
  after 30 s. Tested with a temporary `subst H:`: setup, notes saved encrypted (no plaintext on H:), remembered
  unlock after restart, Ctrl+K copy, clipboard cleared, auto-lock when H: was removed. 2 Rust tests.
- 2026-12-10: extra: Previous versions (`src/versions.rs`, right-click → Previous versions…). Server snapshots
  via FSCTL_SRV_ENUMERATE_SNAPSHOTS and `@GMT-` paths, local shadow copies via one UAC prompt (list cached in
  %LOCALAPPDATA%\Files\shadows.json), restore (replace or merge), copy, compare folder with a version, read-only
  banner when browsing a snapshot. Tested with FILES_TEST_SNAPSHOTS fake snapshots: easy list hides unchanged
  versions, replace restore (old one in the Recycle Bin), compare + restore a deleted file, banner restore with
  the conflict dialog. Not tested here (no share snapshots, no admin): real H: snapshots and local restore points.
- 2026-12-10: Feedback fixes. Notes: Lock now awaits save + lock and stays locked (no remembered auto-unlock
  until you click Unlock); new note asks "Copy each line" or "One text" (per-note mode, switchable); notepad icon.
  Previous versions: snapshot list asked from the item's own folder up to the share root (root may be unreadable
  or a DFS link), 64 KB buffer and ERROR_MORE_DATA accepted, and a diagnostic note in the window. Tested notes in
  the app (lock/reopen/unlock, both modes); versions note checked on \\localhost\C$ (loopback answers error 1).
- 2026-12-11: Build script scripts/build-installer.ps1 (build number +1 per build, Files_x64_EN_<version>.exe on
  the Desktop, About reads the version). UI: eye button "Hidden files" next to Tools replaces the sidebar switch;
  sidebar bottom shows tools picked in Settings → Sidebar (default Previous versions, Notes, Compare folders);
  Notes open in their own tab (note list in the sidebar, note in the middle, toolbar search filters notes, file
  shortcuts and drag/marquee off there). Tested in the app over CDP: eye toggle, settings pick, notes tab setup,
  both note modes, toolbar search, typing survives F5, lock/unlock, Back to folders.
- 2026-12-11: Notes folder is picked once per PC on first open (suggests H:\Files, Browse…), saved in
  %LOCALAPPDATA%\Files\notes-location.txt; Rust refuses a second pick. Tested: bad parent rejected, setup in
  the picked folder, notes.key + notes.vault created there, changing it again refused.
- 2026-12-11: Note options (One text / Copy each line, Secret) only in edit mode; New note opens editing (no
  menu). Secret notes fully masked; Show and Edit need the password (notes_verify, checks it against notes.key
  without changing anything). Tested in a separate test folder: wrong password refused, right one shows, Edit
  asks first, masked again after leaving the note.
- 2026-12-11: Done on a secret note masks it at once (it stayed visible until you left the note). Tests use
  FILES_TEST_NOTES_DIR so they never touch the saved notes folder. Tested: masked after Done, Show with password,
  masked again after Edit → Done.
- 2026-12-11: Sidebar: the Favorites section is called "Home"; folder rows have no expand arrows any more (a click opens
  the folder). Section headers (Network, Library, Tags) still fold.

## Round 3 (2026-12-11)

Picked from the idea list: 1 command palette, 2 undo history, 7 long path checker, 8 check copies, 11 7z and
tar as folders, plus two drive fixes.

- [x] Drives: letter first, "(C:) Local Disk" and "(H:) share (server)"; drives hidden by Explorer's NoDrives
  policy (HKCU and HKLM) are left out of the sidebar, This PC and Ctrl+K, but a typed path opens them.
  FILES_TEST_NODRIVES (a bit mask) replaces the registry for tests.
- [x] Command palette: Ctrl+Shift+P (or ">" in Ctrl+K) lists every command, tool, sort, split view and setting
  (switches turn on/off, choices like Theme: Dark, sidebar tools) without the short-list limit.
- [x] Undo history: Ctrl+Shift+H or Tools → Undo history. The last 50 changes with times; click one to undo it
  and everything after it, one step at a time with the same checks as Ctrl+Z (stops at the first that fails).
- [x] Long path checker (Tools, or right-click a folder): paths over 259 characters, names over 255, trailing
  space or dot, reserved names, characters Windows doesn't allow; with "Copy to" it shows each path's length in
  the destination. Junctions aren't followed. Up to 5,000 findings.
- [x] Check copies (Settings → Copy and move, off by default): the queue reads each copied file back and compares
  every byte; a mismatch removes the copy, keeps a move's original and shows "N copies didn't match".
- [x] 7z, tar, tar.gz and tgz open like folders (pure Rust: sevenz-rust2, tar, flate2), listings cached per file
  size and date; copying out of them goes through the copy queue like ZIP. Whole-archive extract still uses
  7-Zip or Windows' tar.

Log:
- 2026-12-11: Round 3 built. 47 Rust tests pass (new: check copies, long paths, tar/tar.gz, 7z via 7-Zip). Tested
  in the app over CDP with FILES_TEST_NODRIVES=32: F: gone from the sidebar and This PC, "(C:) Lokal disk", typed
  F:\ still opens; Ctrl+Shift+P lists 94 rows, "check copies" turns the setting on; a 5 MB copy showed "2 copies
  checked"; undo history undid that copy, then 5 steps at once (3 new folders + renames); the long path checker
  found 4 long paths, a trailing dot and nul.txt, and 4 more with a 200-character destination; Enter opened x.7z
  and z.tgz as folders, a file copied out of the 7z arrived intact.
- 2026-12-11: Review fixes. A ZIP entry that can't be read (password) fails on its own instead of stopping the
  extract (Rust test with a mixed ZIP made by 7-Zip). Real folders named like archives ("x.tar") are learned from
  listings and work as folders (tested: opened, pasted into). A 7z Files can't read (password-protected,
  damaged) opens in its own app with a short note. Ctrl+Shift+P in the notes tab leaves out file commands.
  Tested a move to \\localhost\C$ with Check copies on: copied, read back (verified 1), original removed.
  Not tested: a real NoDrives policy (none set on this PC; FILES_TEST_NODRIVES stood in) and a real mapped drive's
  "(H:) share (server)" name.
- 2026-12-14: Opening and dragging out fixed.
  - Opening went through a hidden PowerShell that swallowed errors. Files now calls ShellExecuteEx directly, with
    the file's own folder as working folder; UAC and "Open File - Security Warning" prompts come from Windows, and
    a failure shows a message. Tested in the app: an .exe started from a local folder and from \\localhost\C$.
  - Dragging to the desktop: the page gets the mouse press in WebView2's own process, so Windows' drag loop thought
    the button was already up and dropped at once. `src/dragout.rs` has its own drop source that reads the real
    button, and uses the shell's data object. The target now picks move or copy, like File Explorer (before: always
    copy). Reported working by hand with a real mouse; whether a same-drive drop moved or copied wasn't confirmed.
    49 Rust tests pass. If the button is already up, Windows' drag loop used to wait until the mouse moved again (it
    hung a test for over a minute); a posted release now ends it at once (new test). A file that's gone gives a message, both when opening and when dragging.
  - Not tested: a program that asks for admin rights, a mapped drive letter, a file type without an app, and
    dragging with swapped mouse buttons.
- 2026-12-17: Brought over from this PC onto the home version: opening (.exe, also on a share) and dragging out
  (above), plus three ideas from Arke (ideas only, no code: Arke is AGPL).
  - An offline server answers in 1.5 s: "“server” isn't answering..." (was 21 s here). Port 445 is tried first;
    a server that answers is remembered for 30 s. \\localhost shares still open (44 ms).
  - A real content security policy: no inline or outside scripts. Previews can't read Files's own data (also where
    Settings= put it), %APPDATA%, browser profiles, .ssh, notes.key/notes.vault. Images in AppData\Roaming no
    longer preview; thumbnails still show.
  - The right-click menu is built in a helper, `files.exe --menu-host` (`src/menuhost.rs`), one per menu thread of
    `shellmenu.rs`. A crashing extension ends only the helper; the next right-click starts a new one.
  - Tested in the app: probe.exe started from C:\ and from \\localhost\C$ with its own folder as working folder; a
    missing file gives "isn't there any more" for opening and dragging; an injected onerror handler was blocked;
    killed the menu helper, the next menu came at once (23 items) and the window stayed; no helper is left after
    Files closes. 66 Rust tests pass; window tests 53 of 55: "undoing a move that is only half done" passes on its
    own, "coming back to the window doesn't search again" searches all of C:, which takes over 15 s on this PC.
  - Not tested: Properties or Open with from the helper, a real crashing extension, video/audio previews, a mapped
    drive letter to an offline server, dragging to the desktop by hand.
- 2026-12-17: The installer takes ordinary arguments:
  `Files_x64_EN_<ver>.exe /silent Updates="0" AllUsers="2" D="C:\Programmer" Settings="C:\Test"`, typed straight
  into cmd or PowerShell (no Start-Process -ArgumentList). The command line is split by Windows (CommandLineToArgvW),
  so quotes work as for any program, also around a path with spaces. `/silent` is the same as `/S`; `Users=` is now
  `AllUsers=`. The installer starts with the rights it is given (it asked for "highest", which made an administrator's
  PowerShell refuse to start it): for everyone it needs an administrator; in a window, an administrator is asked by
  Windows (UAC), silent it stops with exit code 2. Tested (not as administrator): that exact command gives exit 2 and
  installs nothing, from PowerShell and cmd; AllUsers="3" gives exit 2; AllUsers="1" with D= and Settings= paths with
  spaces installed into that folder with the right files.ini, and uninstalled silently.
  - Uninstalling a Files installed for everyone left it in the list of apps (HKLM): MULTIUSER_INSTALLMODE_DEFAULT_CURRENTUSER
    made the uninstaller remove the per-user entry. It now removes the one for everyone, asking for rights like the
    installer. Tested with an administrator: AllUsers="2" from a normal window (UAC, exit 0), uninstall from a normal
    window like Settings > Apps (UAC, files and entry gone); the exact command above silent as administrator (exit 0,
    files.ini with Settings and Updates=0), then a silent uninstall (files and entry gone).
  - Not tested: an in-app update of a Files installed for everyone, SCCM as SYSTEM.
- 2026-12-17: Your own tags, and every tool has its own icon.
  - New tag… (sidebar, item right-click menu), and right-click a tag → Edit tag… (name, one of the six colors) or
    Delete tag (takes it off every item, sends a pane showing it to This PC). The six built-in tags can be renamed,
    recolored and deleted too; their ids stay their color, so tags saved before still match. Keys 1–9 instead of 1–6.
  - Tool icons: Folder size map (treemap), Previous versions (history), Attributes and dates (calendar), Long path
    checker (ruler), Permissions (key); before, three icons were shared by two or three tools.
  - Tested: a window test makes a tag from the right-click menu on a file, renames it, finds it after a restart and
    deletes it (the item loses it, the built-in tags stay). Looked at all 15 tool icons side by side.
  - Not tested: more than nine tags in the sidebar, dragging files onto a tag you made.
- 2026-12-17: Folder size map like TreeSize: Tree (unfolds in place, sortable columns), Map (squarified treemap,
  4 levels, a color per level, files directly in a folder as a striped box), File types (stacked bar + table, click
  for that type's largest files), Age (5 groups), Largest files (age and type filters), right-click menus.
  `sizemap.rs` counts types and ages during the scan and gives the map nested (`tool_sizemap_stats`, `tool_sizemap_map`).
  - Tested: Rust test for types, ages and the map; a window test goes through all five views; screenshots of each
    view on F:\Projekter\Files (2.7 GB, 8,258 files).
  - Not tested: a whole drive like C: (866k files: memory and how long the map takes to draw), dark mode, deleting
    from the map. Types and Age keep the numbers from the scan after something is deleted, until Scan again.
- 2026-12-18: Remote desktop in a tab. Saved connections (`rdp.rs`, data_dir/rdp.json; a saved password in the vault
  as `Files/Rdp/<id>`): name, computer[:port], folder, sign-in (ask / an identity / a saved password), clipboard,
  drives, star. Sidebar group Remote desktops by folder, a list window (search, star, edit, duplicate, move, copy
  address, delete, rename a folder). A tab is `::rdp:<id>`; the screen is MsRdpClient10 (mstscax) hosted by
  `files.exe --rdp-host` as a child window of Files, one helper per tab; it hides in other tabs and while a menu,
  window or the palette is open. Deleting an identity turns its connections to Ask. Restored tabs wait for Connect.
  - Tested: a window test adds a connection, opens it in a tab (helper stubbed), stops, finds it after a restart in
    the list and deletes it. The helper for real inside Files against an unreachable address: connecting, then
    Windows' own error text (reason 516). Screenshots of the editor and the list.
  - Not tested: a real RDP server (none here), so not yet: drawing above the page, sign-in, resizing, keyboard focus,
    high DPI, a saved password or identity reaching the server.
  - Skipped: .rdp import/export, gateway, multi-monitor, a reachability dot, RDP in split view.
  - Sign in: a third choice, With one of your saved identities, with its own list of the identities and New identity…
    (with none saved, picking it opens Add identity; cancelling comes back to the form with what was typed).
    Tested: screenshots of that path with no identities. Not tested: the list with identities in it (none here,
    and tests don't make real ones).
