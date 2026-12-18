# Files

A file explorer for Windows built with Rust and Tauri. The window has no Windows title bar: tabs, minimize, maximize and close sit in Files's own title bar.

## Run

```powershell
cargo run
```

Build a fast, standalone `files.exe`:

```powershell
cargo build --release
```

## Install on another PC

Build the installer (needs `cargo install tauri-cli --locked`, and Node.js 22 or newer for the tests):

```powershell
.\scripts\build-installer.ps1
```

It runs all tests first (a few minutes). If one fails, no installer is made and the version stays as it was.

Every run raises the build number (the last part of the version: 0.2.1 → 0.2.2), writes it to `Cargo.toml` and
`tauri.conf.json`, builds, and puts `Files_x64_EN_<version>.exe` (about 3.5 MB) on the Desktop, removing older ones.
`-Minor` or `-Major` raises those parts too. Settings → About shows the installed version. Copy the installer to
the other PC and run it. It installs for the current user without admin rights, under `%LOCALAPPDATA%\Files`, with a Start menu
shortcut, and can be removed from Settings → Apps. Windows 10 and 11 already have the WebView2 runtime Files needs.
Settings, saved identities and Robocopy jobs stay on each PC.

### Updates

Files checks GitHub once a day for a newer release (Settings → About, where you can also turn it off or check now).
Nothing is installed until you click **Install**; Files then closes, installs and opens again. Every installer is
signed, and Files only installs one whose signature matches the key built into it.

Without internet, the installer itself is the update. Copy a newer one to the PC (a USB stick, a share) and
double-click it: if an older Files is installed, it updates without any questions, keeps settings and shortcuts,
and opens Files again. Or run it silently, for example from SCCM, Intune or a script:

```powershell
.\Files_x64_EN_0.2.8.exe /S
```

`/S` (or `/silent`) installs or updates without any window (a running Files is closed first); add `/R` to start Files again
afterwards. The exit code is 0 when it worked and 2 when a choice below was wrong or needs administrator rights.

### Choices when installing

Add any of these to the installer's command line. They are ordinary arguments, the same in cmd, PowerShell, a
shortcut or SCCM (no `-ArgumentList`); names are in any case, and quotes are only needed around a path with spaces.

| Choice | What it does |
|---|---|
| `AllUsers="1"` | Only for the person installing (the default), in `%LOCALAPPDATA%\Programs\Files`. No admin rights. |
| `AllUsers="2"` | For everyone on the PC, in Program Files. Needs administrator rights (SCCM as SYSTEM has them). |
| `D="C:\Programmer"` | Installs in `C:\Programmer\Files` (a folder already called `Files` is used as it is). |
| `Settings="D:\Settings"` | Keeps settings in `D:\Settings\Files`, a hidden folder. `%USERNAME%` and other variables work. |
| `Updates="0"` | Files doesn't look for updates; `Updates="1"` turns it back on (the default). |

```powershell
.\Files_x64_EN_0.2.8.exe /silent Updates="0" AllUsers="2" D="C:\Programmer" Settings="D:\Settings\%USERNAME%"
```

`Settings` and `Updates` are kept in `files.ini` next to `files.exe`, and an update that doesn't give them keeps
what was chosen. An update without `AllUsers` follows the Files that is installed; one installed for everyone is only
updated by an administrator, and Files says so in Settings › About instead of offering updates. Moving settings
with `Settings=` starts with fresh settings; nothing is copied from the old place. The installer is
`installer/installer.nsi`: Tauri's template with the changes marked "Files:".

To publish an update, build with `-Publish` (needs `gh auth login`); it makes a GitHub release with the installer,
its signature and the `latest.json` that Files asks for:

```powershell
.\scripts\build-installer.ps1 -Publish -Notes "What changed"
```

The signing key is `%USERPROFILE%\.tauri\files-updates.key`, outside the repo. Keep a backup of it: installed copies
only accept updates signed with this key, so without it they have to be reinstalled by hand.

If the project lives in a synced folder (OneDrive, Dropbox), keep the build output elsewhere with a local `.cargo/config.toml` (it is git-ignored):

```toml
[build]
target-dir = "C:/Users/<you>/AppData/Local/files-build"
```

Run all tests (needs Node.js 22 or newer for the window tests):

```powershell
.\scripts\test.ps1
```

The window tests in `tests/ui` start the real app in a window of its own, with its own settings, and use it with mouse
and keyboard in a throwaway folder. They take about a minute and a half. A window opens five times and may come to the
front, so don't type in it. A Files that is already open is left alone. The tests never use your clipboard, open a program or touch what else is in the Recycle Bin. `.\scripts\test.ps1
-Window -Name "rename"` runs only some of them. To try a changed `ui/index.html` without building, run
`$env:FILES_UI = "ui/index.html"; node --test --test-concurrency=1 "tests/ui/*.test.mjs"`.

## Layout

- `src/main.rs` — all file-system work: listing folders, drives, search, copy/move, rename, Recycle Bin, opening files.
- `src/dragout.rs` — dragging files out to the desktop, File Explorer and other programs.
- `src/menuhost.rs` — builds the Explorer right-click menu in a helper process (`files.exe --menu-host`), so a crashing menu extension can't take Files down.
- `ui/index.html` — the interface. It calls the Rust commands with `invoke`.
- `tauri.conf.json` — window setup (frameless, size) and file access for previews.
- `capabilities/default.json` — what the UI may do with the window.

## Use Files instead of File Explorer

Settings → **Default file manager** → *Use Files instead of File Explorer*. Opening File Explorer (the taskbar
icon, Start, Win+E), the This PC and Home icons, and double-clicking a folder or drive then open Files (in the running
window, as a new tab). Control Panel, the Recycle Bin and other special places still open in File Explorer.
Turning it off restores File Explorer exactly; [docs/restore-explorer.reg](docs/restore-explorer.reg) does the same by
double-click, and `files.exe --default-fm on|off` from a terminal. `files.exe <folder>` and `files.exe /select,<file>`
work like `explorer.exe`.

## Big folders

A folder with more than 500 items draws only the rows on screen, in the icon and details views, so 10,000 files
open and refresh in about 0.1 s. The scroll bar, Home, End, Ctrl+A and Shift-selections still cover all of them.
Content search results with a line of text and the column view draw everything (the column view up to 3,000 per
column), as before.

## Copy queue

Copying and moving run in a panel above the status bar: progress, speed and time left, with Pause, Resume and
Stop. When a name already exists, Files shows both files' size and date and asks Replace (the old one goes to the
Recycle Bin; on a network drive or USB stick, which have none, Files says that it is deleted for good), Skip or
Keep both (adds a number), optionally for the rest of the job. Errors don't stop the job; it lists what couldn't
be copied at the end, and what Windows refused you on this PC's own drives can be copied again as administrator. Robocopy runs show in the same panel and keep going if you close
their window.

Jobs that use different disks run at the same time, so a copy to a USB stick doesn't wait for one between two
other disks. Jobs that share a disk wait their turn, in the order they were started. Two drive letters on one
physical disk count as one disk, and a network path counts as its server.

A file that is open in a program is named together with that program, with **Who is using this?** and **Try again**,
which takes only the files that were open. A file that can't be moved stays where it was, without a copy in the new
place, and one that can't be replaced is left as it is. Robocopy, ZIP files and tabs with a saved identity show
the error without Try again.

**Check copies** (Settings → Copy and move) reads each copied file back and compares it with the original. A
file that doesn't match is removed and listed as an error, and a move keeps the original. It takes about twice
as long. The read-back can come from Windows' cache, so it catches bad copies, not every disk fault.

## Git status

In a folder that belongs to a Git repository, files show small badges: M changed, A added, U new, ! conflict.
Ignored files are faded. The location bar shows the branch and how many files are changed; click it to open the
Git window. Needs Git to be installed.

The Git window (click the branch, or Tools → Git, or Ctrl+K "Git") does the everyday things: see what changed
with a diff, tick files to stage them, commit (Ctrl+Enter; with nothing ticked it commits everything), fetch,
pull (only when nothing has to be merged), push (the first push sets up tracking), switch or create branches,
throw away changes to a file (new files go to the Recycle Bin), see the last 40 commits, and turn a folder into a
repository. Anything more (merges, rebases, stashes) is for a terminal.

## Workspaces

Right-click the tab bar and choose "Save tabs as workspace…" to keep the open tabs, split views and identities
under a name. Open, update or delete workspaces from the same menu or from Ctrl+K.

## Attributes and dates

Select files (Ctrl+A works for thousands), right-click → Tools → "Attributes and dates". Turn Read-only, Hidden
and Archive on or off, and set the Modified and Created dates to a date you pick, to the other date, or to when
each photo was taken (from the camera's EXIF data). The preview shows what changes before you apply, and Ctrl+Z
puts everything back.

## Terminal as administrator or as an identity

Right-click a folder for "Open Terminal as administrator" (see [Administrator](#administrator)). In a tab with a saved identity,
"Open PowerShell as <identity>" opens PowerShell in that folder with the identity's network access, the same way
the tab works.

## Delete the undeletable

Delete permanently (Shift+Del) also removes what Windows' own delete refuses: very long paths, names ending in
a dot or space, read-only and system files. If the Recycle Bin refuses something, Files offers to delete it
permanently. Files that are open in a program are listed with "Who is using this?" and Try again.

**Network drives and USB sticks have no Recycle Bin.** Windows deletes for good there, even when a program asks
for the Recycle Bin, and says it went well. So Files asks first ("Delete permanently instead?"), Replace says the
old file is deleted for good, and Restore in Previous versions keeps the current file next to it as
`name (before restore <date and time>)` instead.

## Administrator

Whenever something needs administrator rights, Files asks in a window of its own who signs in: your own account
(when it is an administrator), one of your saved identities, or another account with its user name and password
(`PC\admin`, `admin@mithjem`, `admin@mithjem.dk`; without a domain it is an account on this PC). Cancel stops
it. Windows then asks Yes/No itself (UAC). A typed password is only used then: it isn't
saved, written to a file or put on a command line, and the sign-in window is emptied afterwards.

Used for: restore points (look up, make, delete), Terminal as administrator, schedules for Robocopy jobs on PCs
where only administrators may make them, and file changes Windows refuses you on this PC's own drives: a new
folder or file, rename, delete (for good: an administrator's Recycle Bin isn't yours), and copy or move (a
button in the copy panel). On network drives the server decides, so Files doesn't offer it there. Installing
updates for everyone and programs that ask for administrator rights themselves still get Windows' own prompt.

## Search by name

Type in the search box (Ctrl+F) to search names in the open folder and everything below it. Results show as they are
found, up to 5,000, and Stop ends the search and keeps what it found. `node_modules`, `.git`, `WinSxS` and the Recycle
Bin are not searched. F5 searches again.

## Search inside files

Click the document button in the search box (or press Ctrl+Shift+F), type a word and press Enter. Files reads
the text files, logs, scripts and Word/Excel/PowerPoint documents in the folder and its subfolders and shows each
match with its line while it searches; filter by type, size and date, or Stop at any time.

## Network

Type `\\server` in the address bar to see its shares as folders; servers you've opened stay in the sidebar under
Network. Right-click a share to map it as a drive letter (as you or as a saved identity, optionally reconnecting
at sign-in); right-click a mapped drive to disconnect it.

Drives show their letter first, like **(C:) Local Disk** and **(H:) Files (server)**. Drives that Windows hides
from File Explorer by policy (the `NoDrives` setting, often set by Group Policy for network drives) stay hidden in
Files too: not in the sidebar, This PC or Ctrl+K. Typing the path, like `H:\`, still opens one.

## Saved Robocopy jobs

In the Robocopy window, give the copy a name and click Save as job. Tools → Robocopy jobs lists them: run one
again, edit, duplicate or delete it, open its log, or schedule it daily, weekly or at sign-in. Scheduled jobs run
through Windows Task Scheduler without a window, also when Files is closed.

## ZIP, 7z and tar files

A .zip, .7z, .tar, .tar.gz or .tgz opens like a folder: browse it, preview files with Space, and copy or drag
files out to extract them. Archives open read-only. Right-click one for Extract here or Extract to “name\”, or
any files for Compress to “name.zip”; these run in the copy queue. Whole 7z, rar and tar archives extract through
7-Zip if it's installed, otherwise through Windows' own tar. Password-protected 7z files can't be browsed.

## Hidden files and sidebar tools

The eye button next to Tools (the wrench) shows or hides hidden files: crossed out while they're hidden,
highlighted while they're shown (Ctrl+H does the same). The bottom of the sidebar has a row of tool icons (hover
for the name), at first Previous versions, Notes and Compare folders. Pick which ones under Settings → Sidebar.

## Tags

Six tags come with Files. Make your own with **New tag…** under Tags in the sidebar or in an item's right-click
menu (that one also puts the new tag on the item). Right-click a tag in the sidebar to rename it, change its color
or delete it; deleting a tag only takes it off the items, the files aren't touched. Keys 1–9 toggle the first nine
tags on the selection.

## Previous versions

Right-click a file or folder → **Previous versions…** (or Tools → Previous versions for the open folder). Like
File Explorer's Previous Versions tab, it lists the versions Windows has kept:

- **Network drives and shares** (like `H:`): the file server's snapshots. No admin needed.
- **This PC's own drives**: restore points (shadow copies). Looking them up needs administrator rights once
  (see [Administrator](#administrator)); Files remembers the list after that.

Pick a date, then **Open** (folders open in a new tab, read-only, with a banner and **Restore selected**),
**Restore** (the current one goes to the Recycle Bin, or stays next to it on a drive without one), **Copy** (paste it anywhere), or **Compare with now**
(folders: what was deleted, added or changed since, with checkboxes to restore). Only versions that differ are
listed. **Advanced** shows every snapshot, Merge restore (asks about each conflict), the snapshot path, and for
local drives: make or delete restore points and see the space they use. If no versions show, Advanced (and the
empty list) says what Files asked the server and what it answered, including the Windows error number.

## Encrypted notes

Tools → Notes (or Ctrl+K, "Notes") opens Notes in a tab of its own: the note list fills the left side, the open
note the middle, and the search box searches your notes. **Back to folders** (bottom left) returns. The first time Notes opens on a PC, you pick the folder they live in (suggested: `H:\Files`, a network drive).
That choice is saved on the PC and can't be changed in Files afterwards. The folder holds
`notes.vault` (the notes, AES-256-GCM) and `notes.key` (the key, wrapped by your password through Argon2id).
Nothing readable is written to the PC.

- **New PC:** connect `H:`, open Notes, pick the same folder, type your password. Your notes are there.
- **Lost PC or no `H:`:** the notes don't open. The PC never had the key file.
- **Another Windows user on your PC:** can't read them. "Remember on this PC" is protected by your Windows login
  (DPAPI), and it's useless without `notes.key` on `H:`.
- **Forgot the password:** use the recovery code shown once at setup, then pick a new password.
- **New note** opens straight in edit mode. While editing you choose *One text* (shown and copied as one piece)
  or *Copy each line* (every line gets its own copy button), and whether the note is *Secret*. These options
  only show while editing.
- **Secret notes** show as `**********`. **Show** and **Edit** ask for your notes password first, so Secret can't
  be switched off without it. Copy works without showing. Leaving the note masks it again.
- **Lock:** locks right away and stays locked, also with "Remember on this PC", until you click Unlock (no
  password needed when it's remembered).
- **Copy-paste:** Ctrl+K finds a note by title and Enter copies it. Lines of a
  Secret note are hidden, kept out of the Win+V clipboard history, and cleared from the clipboard after 30 seconds.
- **Auto-lock:** after 15 minutes without use, and within 30 seconds of `H:` disconnecting.

## Tools

### Remote desktop

Remote desktops open in a tab, next to your folders. **Add remote desktop…** under Remote desktops in the sidebar:
a name, the computer (`server01`, `server01.contoso.local:3390`), a folder to file it under, and how to sign in:
Windows asks each time, with one of your saved identities (picked from a list, or New identity… right there), or with a password saved for this
connection (kept in Windows Credential Manager, never in Files' own files). Copy and paste and this PC's drives
can be passed through. **All remote desktops…** (also in the wrench menu) lists them by folder with search,
star, edit, duplicate, move to folder, copy address and delete; right-click a folder to rename it. The remote screen
is Windows' own Remote Desktop control, in a helper process: if it crashes, Files stays. It hides while a menu or
window is open in Files. What the connection did (connected, dropped and why) is written to `rdp-log.txt` in Files'
settings folder.

All tools also work in a tab with a saved identity: they run in that identity's helper process, which reaches the
network as the identity, also for the programs a tool starts (PowerShell, Robocopy, Git).

The wrench button in the toolbar, the command palette (Ctrl+K or Ctrl+Shift+P) and right-click → Tools open these:

- **Check hash** — SHA-256, SHA-1, MD5 and SHA-512 of a file, match against a pasted hash, compare two files,
  and see who signed an .exe or .msi
- **Folder size map** — what takes up space in a folder or drive, like TreeSize. **Tree**: folders unfold in
  place with their share of the folder above, size, files and last change (click a column to sort). **Map**: boxes
  sized by what they hold, a color per level; click a folder to go into it. **File types**: a bar of the biggest
  types and a table (click a type for its largest files). **Age**: how much was last changed under a month, 1–6
  months, 6–12 months, 1–3 years or over 3 years ago. **Largest files**: the 500 biggest, by age or type.
  Right-click anything to show it in Files, see it in the map, copy its path or move it to the Recycle Bin.
- **Convert images** — PNG, JPG, WebP, BMP, GIF, ICO and TIFF, with resizing, one or many at a time
- **Who is using this file?** — the programs that keep a file open, and a safe way to end them
- **Rename many** — find/replace, numbering, dates and case for many items at once, with a preview
- **Find duplicates** — identical files under a folder, and remove the extra copies to the Recycle Bin
- **Long path checker** — paths over 260 characters, names ending in a space or dot, reserved names (CON, NUL,
  COM1…) and characters Windows doesn't allow. Give a "Copy to" folder to see which paths get too long there,
  before a copy or Robocopy job fails on them
- **Compare folders** — what differs between two folders (or the two split-view panes) and copy the differences
- **Permissions** — owner and access rules of a file or folder in plain words
- **Copy with Robocopy** — copy or move with Windows' Robocopy: mirror, skip newer files, retries, threads,
  exclusions, a test run and a log, with the exact command shown. When you copy, paste or drag, Files asks
  "normal or Robocopy?" (Settings → Copy and move can make it always one way)

How they are built, and the progress log, is in [docs/TOOLS-PLAN.md](docs/TOOLS-PLAN.md).

## Keys

| Key | Action |
| --- | --- |
| Enter / double-click | Open folder, or open file in its default app |
| Backspace, Alt+Left / Alt+Right | Back / forward |
| Alt+Up | Up one folder |
| Alt+Enter | Properties |
| Ctrl+N | New window |
| Ctrl+, | Settings |
| Ctrl+L | Type a path |
| Ctrl+K | Go to anything |
| Ctrl+Shift+P | All commands, tools and settings (or type `>` in Ctrl+K) |
| Ctrl+Shift+H | Undo history: the last 50 changes; undo down to any of them |
| Ctrl+F | Search this folder and its subfolders |
| Ctrl+Shift+F | Search inside files |
| Ctrl+T / Ctrl+W / Ctrl+Tab | New tab / close tab / next tab |
| Ctrl+Shift+T | Reopen the tab you closed last (with its history and split view); again for the one before |
| Ctrl+C, Ctrl+X, Ctrl+V | Copy, cut, paste |
| Ctrl+D | Duplicate |
| Ctrl+Z / Ctrl+Y | Undo / redo the last 50 renames, moves, copies, new items and Recycle Bin moves |
| F2 | Rename |
| Space | Quick look: a large preview (images zoom with the wheel), arrows for the next item, Space or Esc closes |
| Del / Shift+Del | Recycle Bin / delete permanently |
| Ctrl+Shift+N | New folder |
| Ctrl+H | Show or hide hidden items |
| Ctrl+1 / 2 / 3 | Icons / details / columns. A folder keeps the view you pick there; other folders keep the tab's view |
| Home / End, Shift+Home / Shift+End | First / last item; with Shift, select up to it |
| S, 1–9 | Star, toggle one of the first nine tags |
| F5 | Refresh |
| Ctrl+Shift+S | Split the view into two panes, or close the other pane |
| Tab / F6 | Switch between the two panes |
| F7 / F8 | Copy / move the selection to the other pane |
