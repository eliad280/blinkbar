#![windows_subsystem = "windows"]

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, GetDriveTypeW, GetLogicalDrives};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::Common;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

// ---------- constants ----------
const MOD_ALT: u32 = 1;
const MOD_CTRL: u32 = 2;
const MOD_SHIFT: u32 = 4;
const MOD_WIN: u32 = 8;
const MOD_NOREPEAT: u32 = 0x4000;
const HOTKEY_ID: i32 = 1;
const EM_SETSEL: u32 = 0x00B1;
const EM_SETCUEBANNER: u32 = 0x1501;

const WM_TRAY: u32 = WM_APP + 1;
const ID_TRAY_OPEN: usize = 1;
const ID_TRAY_SETTINGS: usize = 2;
const ID_TRAY_REFRESH: usize = 3;
const ID_TRAY_EXIT: usize = 4;

const ID_CAPTURE: usize = 101;
const ID_STARTUP: usize = 102;
const ID_CURSOR: usize = 105;
const ID_SAVE: usize = 103;
const ID_CLOSE: usize = 104;

const WIN_W: i32 = 640;
const PAD: i32 = 16;
const BAR_H: i32 = 60;
const ROW_H: i32 = 48;
const ICON_SZ: i32 = 32;
const MAX_ROWS: usize = 7;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

fn sc(px: i32, scale: f32) -> i32 {
    (px as f32 * scale).round() as i32
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn loword(v: usize) -> u32 {
    (v & 0xffff) as u32
}
fn hiword(v: usize) -> u32 {
    ((v >> 16) & 0xffff) as u32
}

// ---------- state ----------
#[derive(Clone)]
struct Entry {
    name: String,
    lower: String,
    target: String,
    uwp: bool,
    uri: bool, // launched by opening a URI (Steam / Epic games)
    icon: String, // file to take the icon from (games launched via URI)
}

struct Ui {
    main: HWND,
    search: HWND,
    edit: HWND,
    settings: HWND,
    cap_btn: HWND,
    startup_chk: HWND,
    cursor_chk: HWND,
    follow_cursor: bool,
    tiles: HWND,
    suggest: bool, // true while showing "most used" tiles instead of search results
    font_small: HFONT,
    status: HWND,
    font_edit: HFONT,
    font_row: HFONT,
    font_ui: HFONT,
    brush_bg: HBRUSH,
    scale: f32,
    index: Arc<Mutex<Vec<Entry>>>,
    results: Vec<Entry>,
    icons: Vec<HICON>,
    icon_cache: HashMap<String, HICON>,
    usage: HashMap<String, u32>,
    selected: usize,
    mods: u32,
    vk: u32,
    pending: Option<(u32, u32)>,
    taskbar_created: u32,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn ui<R>(f: impl FnOnce(&mut Ui) -> R) -> R {
    UI.with(|u| f(u.borrow_mut().as_mut().expect("ui not initialised")))
}

// ---------- config ----------
fn config_path() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("blinkbar").join("config.txt")
}

fn load_config() -> (u32, u32, bool) {
    let mut mods = MOD_ALT;
    let mut vk = VK_SPACE.0 as u32;
    let mut follow = false;
    if let Ok(text) = std::fs::read_to_string(config_path()) {
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                if let Ok(n) = v.trim().parse::<u32>() {
                    match k.trim() {
                        "mods" => mods = n,
                        "vk" => vk = n,
                        "follow_cursor" => follow = n != 0,
                        _ => {}
                    }
                }
            }
        }
    }
    (mods, vk, follow)
}

fn save_config(mods: u32, vk: u32, follow: bool) {
    let p = config_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(p, format!("mods={mods}\nvk={vk}\nfollow_cursor={}\n", follow as u32));
}

// ---------- usage history (apps launched from the search bar) ----------
const MAX_FREQUENT: usize = 5;

fn usage_path() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("blinkbar").join("usage.txt")
}

fn load_usage() -> HashMap<String, u32> {
    let mut m = HashMap::new();
    if let Ok(text) = std::fs::read_to_string(usage_path()) {
        for line in text.lines() {
            if let Some((n, target)) = line.split_once('\t') {
                if let Ok(n) = n.parse::<u32>() {
                    m.insert(target.to_string(), n);
                }
            }
        }
    }
    m
}

fn save_usage(m: &HashMap<String, u32>) {
    let p = usage_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text: String = m.iter().map(|(t, n)| format!("{n}\t{t}\n")).collect();
    let _ = std::fs::write(p, text);
}

// most-used apps that are still in the index
fn frequent(index: &Arc<Mutex<Vec<Entry>>>, usage: &HashMap<String, u32>) -> Vec<Entry> {
    let idx = index.lock().unwrap();
    let mut v: Vec<(u32, &Entry)> = idx
        .iter()
        .filter_map(|e| usage.get(&e.target).map(|n| (*n, e)))
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.name.len().cmp(&b.1.name.len())));
    v.into_iter().take(MAX_FREQUENT).map(|(_, e)| e.clone()).collect()
}

fn key_name(vk: u32) -> String {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
        0x20 => "Space".into(),
        0x0D => "Enter".into(),
        0x09 => "Tab".into(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        _ => unsafe {
            let scan = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC);
            let mut buf = [0u16; 64];
            let n = GetKeyNameTextW((scan << 16) as i32, &mut buf);
            if n > 0 {
                String::from_utf16_lossy(&buf[..n as usize])
            } else {
                format!("0x{vk:X}")
            }
        },
    }
}

fn hotkey_text(mods: u32, vk: u32) -> String {
    let mut parts = vec![];
    if mods & MOD_CTRL != 0 {
        parts.push("Ctrl".to_string());
    }
    if mods & MOD_ALT != 0 {
        parts.push("Alt".to_string());
    }
    if mods & MOD_SHIFT != 0 {
        parts.push("Shift".to_string());
    }
    if mods & MOD_WIN != 0 {
        parts.push("Win".to_string());
    }
    parts.push(key_name(vk));
    parts.join(" + ")
}

// ---------- startup (registry via reg.exe) ----------
const STARTUP_VALUE: &str = "BlinkBar";
const LEGACY_STARTUP_VALUE: &str = "Finder"; // name used before the app was renamed

fn reg_value_exists(name: &str) -> bool {
    std::process::Command::new("reg")
        .args(["query", RUN_KEY, "/v", name])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn reg_value_delete(name: &str) {
    let _ = std::process::Command::new("reg")
        .args(["delete", RUN_KEY, "/v", name, "/f"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

fn startup_enabled() -> bool {
    reg_value_exists(STARTUP_VALUE) || reg_value_exists(LEGACY_STARTUP_VALUE)
}

fn set_startup(on: bool) {
    // always drop the old entry; it points to the old executable name
    if reg_value_exists(LEGACY_STARTUP_VALUE) {
        reg_value_delete(LEGACY_STARTUP_VALUE);
    }
    if on {
        let exe = std::env::current_exe().unwrap_or_default();
        let val = format!("\"{}\"", exe.display());
        let _ = std::process::Command::new("reg")
            .args(["add", RUN_KEY, "/v", STARTUP_VALUE, "/t", "REG_SZ", "/d", &val, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    } else {
        reg_value_delete(STARTUP_VALUE);
    }
}

// move settings/history from the old %APPDATA%\finder folder
fn migrate_legacy_data() {
    if let Ok(base) = std::env::var("APPDATA") {
        let (old, new) = (PathBuf::from(&base).join("finder"), PathBuf::from(&base).join("blinkbar"));
        if old.exists() {
            let _ = std::fs::create_dir_all(&new);
            for f in ["config.txt", "usage.txt"] {
                let (from, to) = (old.join(f), new.join(f));
                if from.exists() && !to.exists() && std::fs::copy(&from, &to).is_ok() {
                    let _ = std::fs::remove_file(&from);
                }
            }
            let _ = std::fs::remove_dir(&old); // only succeeds when empty
        }
    }
}

// ---------- app index ----------
fn scan_dir(dir: &Path, out: &mut Vec<Entry>, depth: u32) {
    if depth > 6 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            scan_dir(&p, out, depth + 1);
        } else if p
            .extension()
            .and_then(|x| x.to_str())
            .map(|x| x.eq_ignore_ascii_case("lnk") || x.eq_ignore_ascii_case("url"))
            == Some(true)
        {
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                // shortcut names can contain invisible direction marks
                let name: String = stem
                    .chars()
                    .filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'))
                    .collect();
                let name = name.trim().to_string();
                let lower = name.to_lowercase();
                if lower.is_empty() || lower.contains("uninstall") {
                    continue;
                }
                out.push(Entry {
                    name,
                    lower,
                    target: p.to_string_lossy().into_owned(),
                    uwp: false,
                    uri: false,
                    icon: String::new(),
                });
            }
        }
    }
}

fn scan_uwp() -> Vec<Entry> {
    let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-StartApps | ForEach-Object { $_.Name + \"`t\" + $_.AppID }";
    let Ok(out) = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return vec![];
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut v = vec![];
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}').trim();
        if let Some((name, id)) = line.split_once('\t') {
            if id.contains('!') && !name.is_empty() {
                v.push(Entry {
                    name: name.to_string(),
                    lower: name.to_lowercase(),
                    target: id.to_string(),
                    uwp: true,
                    uri: false,
                    icon: String::new(),
                });
            }
        }
    }
    v
}

// value of a `"key"  "value"` line (Steam VDF / ACF format)
fn vdf_value(line: &str, key: &str) -> Option<String> {
    let parts: Vec<&str> = line.split('"').collect();
    if parts.len() >= 4 && parts[1] == key {
        Some(parts[3].to_string())
    } else {
        None
    }
}

fn steam_root() -> Option<PathBuf> {
    let out = std::process::Command::new("reg")
        .args(["query", r"HKCU\Software\Valve\Steam", "/v", "SteamPath"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some((_, v)) = line.split_once("REG_SZ") {
            let v = v.trim();
            if !v.is_empty() {
                // registry stores forward slashes; shell APIs need backslashes
                return Some(PathBuf::from(v.replace('/', "\\")));
            }
        }
    }
    let d = PathBuf::from(r"C:\Program Files (x86)\Steam");
    d.exists().then_some(d)
}

// returns false when Steam isn't installed
fn scan_steam(out: &mut Vec<Entry>) -> bool {
    let Some(root) = steam_root() else { return false };
    let mut libs = vec![root.clone()];
    if let Ok(t) = std::fs::read_to_string(root.join("steamapps").join("libraryfolders.vdf")) {
        for line in t.lines() {
            if let Some(v) = vdf_value(line, "path") {
                let p = PathBuf::from(v.replace("\\\\", "\\"));
                if !libs.iter().any(|l| l == &p) {
                    libs.push(p);
                }
            }
        }
    }
    for lib in libs {
        let Ok(rd) = std::fs::read_dir(lib.join("steamapps")) else { continue };
        for e in rd.flatten() {
            let fname = e.file_name().to_string_lossy().into_owned();
            if !(fname.starts_with("appmanifest_") && fname.ends_with(".acf")) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
            let mut appid = None;
            let mut name = None;
            let mut installdir = None;
            for line in text.lines() {
                let line = line.trim();
                if installdir.is_none() {
                    installdir = vdf_value(line, "installdir");
                }
                if appid.is_none() {
                    appid = vdf_value(line, "appid");
                }
                if name.is_none() {
                    name = vdf_value(line, "name");
                }
            }
            if let (Some(id), Some(name)) = (appid, name) {
                if name.starts_with("Steamworks") || name.starts_with("Proton") || name.starts_with("Steam Linux Runtime") {
                    continue;
                }
                let icon = installdir
                    .and_then(|d| main_exe(&lib.join("steamapps").join("common").join(d)))
                    .unwrap_or_else(|| root.join("steam.exe").to_string_lossy().into_owned());
                out.push(Entry {
                    lower: name.to_lowercase(),
                    name,
                    target: format!("steam://rungameid/{id}"),
                    uwp: false,
                    uri: true,
                    icon,
                });
            }
        }
    }
    true
}

// largest .exe directly inside a game folder (usually the game itself)
fn main_exe(dir: &Path) -> Option<String> {
    let mut best: Option<(u64, PathBuf)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        let fname = p.file_name()?.to_string_lossy().to_lowercase();
        if !fname.ends_with(".exe") || ["crash", "unins", "redist", "setup", "helper", "launcher_"].iter().any(|b| fname.contains(b)) {
            continue;
        }
        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
        if best.as_ref().map_or(true, |(s, _)| size > *s) {
            best = Some((size, p));
        }
    }
    best.map(|(_, p)| p.to_string_lossy().into_owned())
}

// value of `"key": "value"` in simple JSON
fn json_str(text: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let i = text.find(&pat)? + pat.len();
    let rest = &text[i..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let mut s = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(s),
            '\\' => {
                if let Some(n) = chars.next() {
                    s.push(n);
                }
            }
            _ => s.push(c),
        }
    }
    None
}

fn scan_epic(out: &mut Vec<Entry>) {
    let Ok(pd) = std::env::var("ProgramData") else { return };
    let dir = Path::new(&pd).join(r"Epic\EpicGamesLauncher\Data\Manifests");
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if e.path().extension().and_then(|x| x.to_str()) != Some("item") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
        let (Some(name), Some(app), Some(ns), Some(cat)) = (
            json_str(&text, "DisplayName"),
            json_str(&text, "AppName"),
            json_str(&text, "CatalogNamespace"),
            json_str(&text, "CatalogItemId"),
        ) else {
            continue;
        };
        if let Some(main) = json_str(&text, "MainGameAppName") {
            if !main.is_empty() && main != app {
                continue; // DLC
            }
        }
        let icon = match (json_str(&text, "InstallLocation"), json_str(&text, "LaunchExecutable")) {
            (Some(dir), Some(exe)) if !exe.is_empty() => Path::new(&dir).join(exe).to_string_lossy().into_owned(),
            _ => String::new(),
        };
        out.push(Entry {
            lower: name.to_lowercase(),
            name,
            target: format!("com.epicgames.launcher://apps/{ns}%3A{cat}%3A{app}?action=launch&silent=true"),
            uwp: false,
            uri: true,
            icon,
        });
    }
}

// id of a `URL=steam://rungameid/<id>` shortcut (.url file)
fn steam_url_id(path: &str) -> Option<String> {
    if !path.to_lowercase().ends_with(".url") {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("URL=steam://rungameid/") {
            return Some(rest.trim().to_string());
        }
    }
    None
}

// folders that never hold standalone apps/games worth indexing
fn skip_folder(name: &str) -> bool {
    let n = name.to_lowercase();
    n.starts_with('$')
        || n.starts_with('.')
        || n.starts_with("program files")
        || [
            "windows", "windows.old", "programdata", "users", "appdata", "system volume information", "recovery",
            "msocache", "perflogs", "intel", "amd", "drivers", "temp", "tmp", "node_modules", "target", "steamapps",
            "steam", "epic games", "windowsapps", "config.msi", "onedrivetemp",
        ]
        .contains(&n.as_str())
}

// standalone apps/games without a shortcut: a folder (up to 3 levels below a
// fixed drive root) that directly contains a main .exe
fn scan_exes(dir: &Path, out: &mut Vec<Entry>, depth: u32) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        let Some(fname) = p.file_name().map(|s| s.to_string_lossy().into_owned()) else { continue };
        if skip_folder(&fname) {
            continue;
        }
        if let Some(exe) = main_exe(&p) {
            let name = fname.trim().to_string();
            out.push(Entry {
                lower: name.to_lowercase(),
                name,
                target: exe,
                uwp: false,
                uri: false,
                icon: String::new(),
            });
        } else if depth < 3 {
            scan_exes(&p, out, depth + 1);
        }
    }
}

fn scan_fixed_drives(out: &mut Vec<Entry>) {
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i as u8) as char);
        let w = wide(&root);
        if unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) } == 3 {
            scan_exes(Path::new(&root), out, 1);
        }
    }
}

fn merge_dedup(list: Vec<Entry>) -> Vec<Entry> {
    let mut seen = std::collections::HashSet::new();
    list.into_iter().filter(|e| seen.insert(e.lower.clone())).collect()
}

fn known_desktop() -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s.map(PathBuf::from)
    }
}

fn refresh_index(index: Arc<Mutex<Vec<Entry>>>) {
    std::thread::spawn(move || {
        let mut all = vec![];
        if let Ok(pd) = std::env::var("ProgramData") {
            scan_dir(&Path::new(&pd).join(r"Microsoft\Windows\Start Menu\Programs"), &mut all, 0);
        }
        if let Ok(ad) = std::env::var("APPDATA") {
            scan_dir(&Path::new(&ad).join(r"Microsoft\Windows\Start Menu\Programs"), &mut all, 0);
        }
        // Desktop shortcuts (Steam / Epic shortcuts are usually .url files)
        // the real Desktop (can be redirected, e.g. to another drive) plus the default locations
        let mut desktops: Vec<PathBuf> = vec![];
        if let Some(d) = known_desktop() {
            desktops.push(d);
        }
        for var in ["USERPROFILE", "OneDrive"] {
            if let Ok(d) = std::env::var(var) {
                desktops.push(Path::new(&d).join("Desktop"));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for d in desktops {
            if seen.insert(d.to_string_lossy().to_lowercase()) {
                scan_dir(&d, &mut all, 4);
            }
        }
        if let Ok(d) = std::env::var("PUBLIC") {
            scan_dir(&Path::new(&d).join("Desktop"), &mut all, 4);
        }
        // installed games, even without a shortcut
        let mut games = vec![];
        let steam_found = scan_steam(&mut games);
        scan_epic(&mut games);
        if steam_found {
            // drop leftover Steam shortcuts of games that are no longer installed
            let installed: std::collections::HashSet<String> = games.iter().map(|g| g.target.clone()).collect();
            all.retain(|e| match steam_url_id(&e.target) {
                Some(id) => installed.contains(&format!("steam://rungameid/{id}")),
                None => true,
            });
        }
        all.extend(games);
        // standalone .exe apps/games found on fixed drives (lowest priority)
        scan_fixed_drives(&mut all);
        *index.lock().unwrap() = merge_dedup(all.clone());
        all.extend(scan_uwp());
        *index.lock().unwrap() = merge_dedup(all);
    });
}

fn score(e: &Entry, q: &str) -> Option<i32> {
    let n = &e.lower;
    if n == q {
        return Some(1000);
    }
    if n.starts_with(q) {
        return Some(900 - (n.len() - q.len()).min(100) as i32);
    }
    for (i, _) in n.match_indices(q) {
        let prev = n[..i].chars().last();
        if prev.map_or(true, |c| !c.is_alphanumeric()) {
            return Some(700 - i.min(100) as i32);
        }
    }
    if let Some(p) = n.find(q) {
        return Some(500 - p.min(100) as i32);
    }
    // initials, e.g. "vsc" -> "Visual Studio Code"
    if q.chars().count() >= 2 {
        let mut initials = String::new();
        let mut p = ' ';
        for c in n.chars() {
            if !p.is_alphanumeric() && c.is_alphanumeric() {
                initials.push(c);
            }
            p = c;
        }
        if initials.starts_with(q) {
            return Some(650);
        }
    }
    let mut qi = q.chars().peekable();
    let mut s = 100;
    let mut last = false;
    let (mut first_pos, mut last_pos) = (None, 0usize);
    let mut prev_c = ' ';
    let mut all_ws = true; // every matched char starts a word (initials, e.g. "vsc")
    for (pos, c) in n.chars().enumerate() {
        let word_start = !prev_c.is_alphanumeric();
        prev_c = c;
        if let Some(&qc) = qi.peek() {
            if c == qc {
                if first_pos.is_none() {
                    if !word_start {
                        continue; // fuzzy match must begin at a word start
                    }
                    first_pos = Some(pos);
                }
                last_pos = pos;
                all_ws &= word_start;
                qi.next();
                if last {
                    s += 5;
                }
                last = true;
            } else {
                last = false;
            }
        }
    }
    let span_ok = first_pos.map_or(false, |f| all_ws || last_pos - f <= q.chars().count() + 2);
    if qi.peek().is_none() && span_ok { Some(s) } else { None }
}

fn search(index: &Arc<Mutex<Vec<Entry>>>, q: &str) -> Vec<Entry> {
    if q.is_empty() {
        return vec![];
    }
    let idx = index.lock().unwrap();
    let mut scored: Vec<(i32, &Entry)> = idx.iter().filter_map(|e| score(e, q).map(|s| (s, e))).collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.name.len().cmp(&b.1.name.len())));
    scored.into_iter().take(MAX_ROWS).map(|(_, e)| e.clone()).collect()
}

// ---------- icons ----------
unsafe fn icon_for(e: &Entry) -> HICON {
    unsafe {
        let default = || LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        if let Some(i) = ui(|u| u.icon_cache.get(&e.target).copied()) {
            return i;
        }
        let mut sfi = SHFILEINFOW::default();
        let sz = std::mem::size_of::<SHFILEINFOW>() as u32;
        if e.uwp {
            // Store apps: ask the shell for the icon of the AppsFolder item
            let name = wide(&format!("shell:AppsFolder\\{}", e.target));
            let mut pidl: *mut Common::ITEMIDLIST = std::ptr::null_mut();
            if SHParseDisplayName(PCWSTR(name.as_ptr()), None, &mut pidl, 0, None).is_ok() {
                SHGetFileInfoW(
                    PCWSTR(pidl as *const u16),
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    Some(&mut sfi),
                    sz,
                    SHGFI_PIDL | SHGFI_ICON | SHGFI_LARGEICON,
                );
                CoTaskMemFree(Some(pidl as *const c_void));
            }
        } else {
            let src = if e.uri { &e.icon } else { &e.target };
            if !src.is_empty() {
                let path = wide(src);
                SHGetFileInfoW(PCWSTR(path.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut sfi), sz, SHGFI_ICON | SHGFI_LARGEICON);
            }
        }
        let icon = if sfi.hIcon.is_invalid() { default() } else { sfi.hIcon };
        ui(|u| u.icon_cache.insert(e.target.clone(), icon));
        icon
    }
}

// ---------- search window ----------
unsafe fn get_edit_text(edit: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(edit);
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(edit, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

const TILE_W: i32 = 104;
const TILE_H: i32 = 96;
const TILES_PAD: i32 = 12;
const TILES_GAP: i32 = 14;

// the "most used" tiles live in their own small window, below the bar with a gap
unsafe fn layout_tiles() {
    unsafe {
        let (search, tiles, scale, suggest, n) = ui(|u| (u.search, u.tiles, u.scale, u.suggest, u.results.len()));
        if !(suggest && n > 0 && IsWindowVisible(search).as_bool()) {
            let _ = ShowWindow(tiles, SW_HIDE);
            return;
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(search, &mut r);
        let w = sc(n as i32 * TILE_W + 2 * TILES_PAD, scale);
        let h = sc(TILE_H + 2 * TILES_PAD, scale);
        let x = r.left + ((r.right - r.left) - w) / 2;
        let y = r.top + sc(BAR_H + TILES_GAP, scale);
        let _ = SetWindowPos(tiles, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let _ = InvalidateRect(Some(tiles), None, false);
    }
}

unsafe fn apply_results(results: Vec<Entry>, suggest: bool) {
    unsafe {
        let icons: Vec<HICON> = results.iter().map(|e| icon_for(e)).collect();
        let (search, scale) = ui(|u| {
            u.results = results;
            u.icons = icons;
            u.selected = 0;
            u.suggest = suggest;
            (u.search, u.scale)
        });
        let n = if suggest { 0 } else { ui(|u| u.results.len()) };
        let h = BAR_H + if n > 0 { n as i32 * ROW_H + 8 } else { 0 };
        let _ = SetWindowPos(
            search,
            None,
            0,
            0,
            sc(WIN_W, scale),
            sc(h, scale),
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = InvalidateRect(Some(search), None, false);
        layout_tiles();
    }
}

unsafe fn on_text_changed() {
    unsafe {
        let (edit, index) = ui(|u| (u.edit, u.index.clone()));
        let q = get_edit_text(edit).trim().to_lowercase();
        if q.is_empty() {
            let usage = ui(|u| u.usage.clone());
            apply_results(frequent(&index, &usage), true);
        } else {
            apply_results(search(&index, &q), false);
        }
    }
}

unsafe fn show_search() {
    unsafe {
        let (s, e, scale, follow) = ui(|u| (u.search, u.edit, u.scale, u.follow_cursor));
        let _ = SetWindowTextW(e, w!(""));
        let (index, usage) = ui(|u| (u.index.clone(), u.usage.clone()));
        apply_results(frequent(&index, &usage), true);

        let mut pt = POINT::default();
        if follow {
            let _ = GetCursorPos(&mut pt);
        }
        // (0,0) is always on the primary monitor
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let wa = mi.rcWork;
        let w = sc(WIN_W, scale);
        let x = wa.left + ((wa.right - wa.left) - w) / 2;
        let y = wa.top + (wa.bottom - wa.top) / 5;
        let n = ui(|u| if u.suggest { 0 } else { u.results.len() }) as i32;
        let h = BAR_H + if n > 0 { n * ROW_H + 8 } else { 0 };
        let _ = SetWindowPos(s, Some(HWND_TOPMOST), x, y, w, sc(h, scale), SWP_SHOWWINDOW);
        layout_tiles();
        let _ = SetForegroundWindow(s);
        let _ = SetFocus(Some(e));
    }
}

unsafe fn hide_search() {
    unsafe {
        let (s, t) = ui(|u| (u.search, u.tiles));
        let _ = ShowWindow(t, SW_HIDE);
        let _ = ShowWindow(s, SW_HIDE);
    }
}

unsafe fn toggle_search() {
    unsafe {
        let s = ui(|u| u.search);
        if IsWindowVisible(s).as_bool() {
            hide_search();
        } else {
            show_search();
        }
    }
}

unsafe fn launch(i: usize) {
    unsafe {
        let Some(e) = ui(|u| u.results.get(i).cloned()) else { return };
        ui(|u| {
            *u.usage.entry(e.target.clone()).or_insert(0) += 1;
            save_usage(&u.usage);
        });
        hide_search();
        if e.uri {
            let p = wide(&e.target);
            ShellExecuteW(None, w!("open"), PCWSTR(p.as_ptr()), None, None, SW_SHOWNORMAL);
        } else if e.uwp {
            let args = wide(&format!("shell:AppsFolder\\{}", e.target));
            ShellExecuteW(None, w!("open"), w!("explorer.exe"), PCWSTR(args.as_ptr()), None, SW_SHOWNORMAL);
        } else {
            let p = wide(&e.target);
            // games expect their own folder as the working directory
            let dir = if e.target.to_lowercase().ends_with(".exe") {
                Path::new(&e.target).parent().map(|d| wide(&d.to_string_lossy()))
            } else {
                None
            };
            let dir_ptr = dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr()));
            ShellExecuteW(None, w!("open"), PCWSTR(p.as_ptr()), None, dir_ptr, SW_SHOWNORMAL);
        }
    }
}

unsafe fn move_selection(delta: i32) {
    unsafe {
        let (s, t, changed) = ui(|u| {
            let n = u.results.len() as i32;
            if n > 0 {
                u.selected = ((u.selected as i32 + delta).rem_euclid(n)) as usize;
            }
            (u.search, u.tiles, n > 0)
        });
        if changed {
            let _ = InvalidateRect(Some(s), None, false);
            let _ = InvalidateRect(Some(t), None, false);
        }
    }
}

unsafe fn paint_search(hwnd: HWND, hdc: HDC) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old = SelectObject(mem, bmp.into());

        let (results, icons, selected, scale, font_row) =
            ui(|u| (u.results.clone(), u.icons.clone(), u.selected, u.scale, u.font_row));

        let bg = CreateSolidBrush(rgb(32, 32, 38));
        FillRect(mem, &rc, bg);
        let _ = DeleteObject(bg.into());

        // magnifier icon
        let pen = CreatePen(PS_SOLID, sc(2, scale).max(1), rgb(150, 150, 165));
        let old_pen = SelectObject(mem, pen.into());
        let old_brush = SelectObject(mem, GetStockObject(NULL_BRUSH));
        let cx = sc(PAD + 8, scale);
        let cy = sc(BAR_H / 2 - 2, scale);
        let r = sc(8, scale);
        let _ = Ellipse(mem, cx - r, cy - r, cx + r, cy + r);
        let _ = MoveToEx(mem, cx + r - sc(3, scale), cy + r - sc(3, scale), None);
        let _ = LineTo(mem, cx + r + sc(5, scale), cy + r + sc(5, scale));
        SelectObject(mem, old_brush);
        SelectObject(mem, old_pen);
        let _ = DeleteObject(pen.into());

        if !results.is_empty() && !ui(|u| u.suggest) {
            let sep =CreateSolidBrush(rgb(60, 60, 70));
            let line = RECT { left: sc(PAD, scale), top: sc(BAR_H, scale) - 1, right: w - sc(PAD, scale), bottom: sc(BAR_H, scale) };
            FillRect(mem, &line, sep);
            let _ = DeleteObject(sep.into());

            let hi = CreateSolidBrush(rgb(64, 64, 84));
            let nopen = CreatePen(PS_NULL, 0, rgb(0, 0, 0));
            let op = SelectObject(mem, nopen.into());
            SetBkMode(mem, TRANSPARENT);
            SetTextColor(mem, rgb(240, 240, 245));
            let of = SelectObject(mem, font_row.into());
            for (i, e) in results.iter().enumerate() {
                let top = sc(BAR_H + 4 + i as i32 * ROW_H, scale);
                let bottom = top + sc(ROW_H, scale);
                if i == selected {
                    let ob = SelectObject(mem, hi.into());
                    let _ = RoundRect(mem, sc(PAD / 2, scale), top, w - sc(PAD / 2, scale), bottom, sc(10, scale), sc(10, scale));
                    SelectObject(mem, ob);
                }
                let isz = sc(ICON_SZ, scale);
                let iy = top + (bottom - top - isz) / 2;
                let _ = DrawIconEx(mem, sc(PAD + 2, scale), iy, icons[i], isz, isz, 0, None, DI_NORMAL);
                let mut tr = RECT {
                    left: sc(PAD + 2 + ICON_SZ + 14, scale),
                    top,
                    right: w - sc(PAD, scale),
                    bottom,
                };
                let mut txt: Vec<u16> = e.name.encode_utf16().collect();
                DrawTextW(mem, &mut txt, &mut tr, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
            }
            SelectObject(mem, of);
            SelectObject(mem, op);
            let _ = DeleteObject(nopen.into());
            let _ = DeleteObject(hi.into());
        }

        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
    }
}

unsafe extern "system" fn search_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint_search(hwnd, hdc);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_ACTIVATE => {
                if loword(wp.0) == 0 {
                    hide_search();
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                if hiword(wp.0) == EN_CHANGE {
                    on_text_changed();
                }
                LRESULT(0)
            }
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wp.0 as *mut c_void);
                SetTextColor(hdc, rgb(245, 245, 250));
                SetBkColor(hdc, rgb(32, 32, 38));
                LRESULT(ui(|u| u.brush_bg).0 as isize)
            }
            WM_LBUTTONDOWN | WM_MOUSEMOVE => {
                let y = ((lp.0 >> 16) & 0xffff) as i16 as i32;
                let scale = ui(|u| u.scale);
                let row = (y - sc(BAR_H + 4, scale)) / sc(ROW_H, scale).max(1);
                if y >= sc(BAR_H + 4, scale) {
                    let n = ui(|u| if u.suggest { 0 } else { u.results.len() });
                    if (row as usize) < n {
                        if msg == WM_LBUTTONDOWN {
                            launch(row as usize);
                        } else {
                            let changed = ui(|u| {
                                let c = u.selected != row as usize;
                                u.selected = row as usize;
                                c
                            });
                            if changed {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    }
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

unsafe fn paint_tiles(hwnd: HWND, hdc: HDC) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old = SelectObject(mem, bmp.into());
        let (results, icons, selected, scale, font) =
            ui(|u| (u.results.clone(), u.icons.clone(), u.selected, u.scale, u.font_small));

        let bg = CreateSolidBrush(rgb(32, 32, 38));
        FillRect(mem, &rc, bg);
        let _ = DeleteObject(bg.into());

        let hi = CreateSolidBrush(rgb(64, 64, 84));
        let nopen = CreatePen(PS_NULL, 0, rgb(0, 0, 0));
        let op = SelectObject(mem, nopen.into());
        SetBkMode(mem, TRANSPARENT);
        SetTextColor(mem, rgb(240, 240, 245));
        let of = SelectObject(mem, font.into());
        for (i, e) in results.iter().enumerate() {
            let left = sc(TILES_PAD + i as i32 * TILE_W, scale);
            let top = sc(TILES_PAD, scale);
            let tw = sc(TILE_W, scale);
            let th = sc(TILE_H, scale);
            if i == selected {
                let ob = SelectObject(mem, hi.into());
                let _ = RoundRect(mem, left, top, left + tw, top + th, sc(12, scale), sc(12, scale));
                SelectObject(mem, ob);
            }
            let isz = sc(ICON_SZ, scale);
            let iy = top + sc(12, scale);
            let _ = DrawIconEx(mem, left + (tw - isz) / 2, iy, icons[i], isz, isz, 0, None, DI_NORMAL);
            let mut tr = RECT { left: left + sc(4, scale), top: iy + isz + sc(6, scale), right: left + tw - sc(4, scale), bottom: top + th - sc(4, scale) };
            let mut txt: Vec<u16> = e.name.encode_utf16().collect();
            DrawTextW(mem, &mut txt, &mut tr, DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS | DT_NOPREFIX);
        }
        SelectObject(mem, of);
        SelectObject(mem, op);
        let _ = DeleteObject(nopen.into());
        let _ = DeleteObject(hi.into());

        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
    }
}

unsafe extern "system" fn tiles_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint_tiles(hwnd, hdc);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEACTIVATE => LRESULT(3), // MA_NOACTIVATE: keep focus in the search box
            WM_LBUTTONDOWN | WM_MOUSEMOVE => {
                let x = (lp.0 & 0xffff) as i16 as i32;
                let (scale, n) = ui(|u| (u.scale, u.results.len()));
                let rel = x - sc(TILES_PAD, scale);
                if rel >= 0 {
                    let idx = (rel / sc(TILE_W, scale).max(1)) as usize;
                    if idx < n {
                        if msg == WM_LBUTTONDOWN {
                            launch(idx);
                        } else {
                            let changed = ui(|u| {
                                let c = u.selected != idx;
                                u.selected = idx;
                                c
                            });
                            if changed {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    }
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

unsafe extern "system" fn edit_subclass(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_KEYDOWN => {
                let vk = wp.0 as u16;
                if vk == VK_DOWN.0 {
                    move_selection(1);
                    return LRESULT(0);
                } else if vk == VK_UP.0 {
                    move_selection(-1);
                    return LRESULT(0);
                } else if (vk == VK_RIGHT.0 || vk == VK_LEFT.0) && ui(|u| u.suggest) {
                    move_selection(if vk == VK_RIGHT.0 { 1 } else { -1 });
                    return LRESULT(0);
                } else if vk == VK_RETURN.0 {
                    let sel = ui(|u| u.selected);
                    launch(sel);
                    return LRESULT(0);
                } else if vk == VK_ESCAPE.0 {
                    hide_search();
                    return LRESULT(0);
                }
            }
            WM_CHAR => match wp.0 {
                13 | 27 | 9 => return LRESULT(0),
                0x7F => {
                    // Ctrl+Backspace: delete the previous word
                    let (mut s, mut e) = (0u32, 0u32);
                    let _ = SendMessageW(
                        hwnd,
                        0x00B0, // EM_GETSEL
                        Some(WPARAM(&mut s as *mut u32 as usize)),
                        Some(LPARAM(&mut e as *mut u32 as isize)),
                    );
                    let mut start = s as usize;
                    if s == e {
                        let t: Vec<u16> = get_edit_text(hwnd).encode_utf16().collect();
                        let sp = |c: u16| c == b' ' as u16;
                        while start > 0 && sp(t[start - 1]) {
                            start -= 1;
                        }
                        while start > 0 && !sp(t[start - 1]) {
                            start -= 1;
                        }
                    }
                    let empty = [0u16];
                    let _ = SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(start)), Some(LPARAM(e as isize)));
                    let _ = SendMessageW(hwnd, 0x00C2, Some(WPARAM(1)), Some(LPARAM(empty.as_ptr() as isize))); // EM_REPLACESEL
                    return LRESULT(0);
                }
                1 => {
                    let _ = SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                    return LRESULT(0);
                }
                _ => {}
            },
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

// ---------- settings window ----------
unsafe fn set_text(h: HWND, s: &str) {
    unsafe {
        let b = wide(s);
        let _ = SetWindowTextW(h, PCWSTR(b.as_ptr()));
    }
}

unsafe fn open_settings(msg: Option<&str>) {
    unsafe {
        let (win, cap, chk, status, mods, vk) = ui(|u| {
            u.pending = None;
            (u.settings, u.cap_btn, u.startup_chk, u.status, u.mods, u.vk)
        });
        set_text(cap, &hotkey_text(mods, vk));
        set_text(status, msg.unwrap_or(""));
        let _ = SendMessageW(chk, BM_SETCHECK, Some(WPARAM(if startup_enabled() { 1 } else { 0 })), None);
        let (cchk, follow) = ui(|u| (u.cursor_chk, u.follow_cursor));
        let _ = SendMessageW(cchk, BM_SETCHECK, Some(WPARAM(follow as usize)), None);
        let mut r = RECT::default();
        let _ = GetWindowRect(win, &mut r);
        let (ww, wh) = (r.right - r.left, r.bottom - r.top);
        let x = (GetSystemMetrics(SM_CXSCREEN) - ww) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - wh) / 3;
        let _ = SetWindowPos(win, Some(HWND_TOP), x, y, 0, 0, SWP_NOSIZE | SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(win);
    }
}

unsafe fn key_down(vk: i32) -> bool {
    unsafe { (GetKeyState(vk) as u16 & 0x8000) != 0 }
}

unsafe extern "system" fn capture_subclass(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_SETFOCUS => {
                set_text(hwnd, "Press the new shortcut...");
            }
            WM_KILLFOCUS => {
                let (mods, vk) = ui(|u| u.pending.unwrap_or((u.mods, u.vk)));
                set_text(hwnd, &hotkey_text(mods, vk));
            }
            WM_GETDLGCODE => return LRESULT(0x4 | 0x80), // DLGC_WANTALLKEYS
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wp.0 as u32;
                let is_mod = matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5);
                if !is_mod {
                    let mut mods = 0;
                    if key_down(0x11) {
                        mods |= MOD_CTRL;
                    }
                    if key_down(0x12) {
                        mods |= MOD_ALT;
                    }
                    if key_down(0x10) {
                        mods |= MOD_SHIFT;
                    }
                    if key_down(0x5B) || key_down(0x5C) {
                        mods |= MOD_WIN;
                    }
                    let status = ui(|u| u.status);
                    if mods == 0 {
                        set_text(status, "Use at least one modifier (Ctrl / Alt / Shift / Win).");
                    } else {
                        ui(|u| u.pending = Some((mods, vk)));
                        set_text(status, "");
                        set_text(hwnd, &hotkey_text(mods, vk));
                    }
                }
                return LRESULT(0);
            }
            WM_KEYUP | WM_SYSKEYUP | WM_CHAR | WM_SYSCHAR => return LRESULT(0),
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

unsafe fn apply_hotkey(mods: u32, vk: u32) -> bool {
    unsafe {
        let (main, om, ov) = ui(|u| (u.main, u.mods, u.vk));
        let _ = UnregisterHotKey(Some(main), HOTKEY_ID);
        if RegisterHotKey(Some(main), HOTKEY_ID, HOT_KEY_MODIFIERS(mods | MOD_NOREPEAT), vk).is_ok() {
            ui(|u| {
                u.mods = mods;
                u.vk = vk;
            });
            let follow = ui(|u| u.follow_cursor);
            save_config(mods, vk, follow);
            true
        } else {
            let _ = RegisterHotKey(Some(main), HOTKEY_ID, HOT_KEY_MODIFIERS(om | MOD_NOREPEAT), ov);
            false
        }
    }
}

unsafe fn on_save() {
    unsafe {
        let (status, cap, chk, pending, cur) = ui(|u| (u.status, u.cap_btn, u.startup_chk, u.pending, (u.mods, u.vk)));
        let on = SendMessageW(chk, BM_GETCHECK, None, None).0 == 1;
        set_startup(on);
        let cchk = ui(|u| u.cursor_chk);
        let follow = SendMessageW(cchk, BM_GETCHECK, None, None).0 == 1;
        ui(|u| u.follow_cursor = follow);
        save_config(cur.0, cur.1, follow);
        if let Some((m, v)) = pending {
            if (m, v) != cur {
                if apply_hotkey(m, v) {
                    ui(|u| u.pending = None);
                    set_text(status, "Saved.");
                } else {
                    set_text(status, "That shortcut is taken by another app or the system. Try another.");
                    let (mm, vv) = ui(|u| (u.mods, u.vk));
                    set_text(cap, &hotkey_text(mm, vv));
                    ui(|u| u.pending = None);
                }
                return;
            }
        }
        set_text(status, "Saved.");
    }
}

unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                match loword(wp.0) as usize {
                    ID_SAVE => on_save(),
                    ID_CLOSE => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = ShowWindow(hwnd, SW_HIDE);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

// ---------- main (tray) window ----------
// the icon embedded in the exe (resource id 1, see app.rc)
unsafe fn app_icon(small: bool) -> HICON {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
        let (w, h) = if small {
            (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON))
        } else {
            (GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON))
        };
        LoadImageW(Some(hinst), PCWSTR(1 as *const u16), IMAGE_ICON, w, h, LR_DEFAULTCOLOR)
            .map(|h| HICON(h.0))
            .unwrap_or_default()
    }
}

unsafe fn tray_icon(add: bool) {
    unsafe {
        let main = ui(|u| u.main);
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: main,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: app_icon(true),
            ..Default::default()
        };
        for (i, c) in "BlinkBar".encode_utf16().enumerate() {
            nid.szTip[i] = c;
        }
        let _ = Shell_NotifyIconW(if add { NIM_ADD } else { NIM_DELETE }, &nid);
    }
}

unsafe fn tray_menu() {
    unsafe {
        let main = ui(|u| u.main);
        let menu = CreatePopupMenu().unwrap();
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_OPEN, w!("Open search"));
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_SETTINGS, w!("Settings"));
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_REFRESH, w!("Refresh app list"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_EXIT, w!("Exit"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(main);
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, None, main, None);
        let _ = PostMessageW(Some(main), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_HOTKEY => {
                toggle_search();
                LRESULT(0)
            }
            WM_TRAY => {
                match lp.0 as u32 {
                    WM_LBUTTONUP => toggle_search(),
                    WM_RBUTTONUP => tray_menu(),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                match loword(wp.0) as usize {
                    ID_TRAY_OPEN => show_search(),
                    ID_TRAY_SETTINGS => open_settings(None),
                    ID_TRAY_REFRESH => {
                        let idx = ui(|u| u.index.clone());
                        refresh_index(idx);
                    }
                    ID_TRAY_EXIT => {
                        tray_icon(false);
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            m if m != 0 && ui(|u| u.taskbar_created) == m => {
                tray_icon(true);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

// ---------- setup ----------
unsafe fn make_font(h: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -h,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        )
    }
}

unsafe fn child(
    parent: HWND,
    class: PCWSTR,
    text: &str,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: usize,
    hinst: HINSTANCE,
    font: HFONT,
) -> HWND {
    unsafe {
        let t = wide(text);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(t.as_ptr()),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
            x,
            y,
            w,
            h,
            Some(parent),
            Some(HMENU(id as *mut c_void)),
            Some(hinst),
            None,
        )
        .unwrap();
        let _ = SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        hwnd
    }
}

fn main() {
    unsafe {
        let _mutex = CreateMutexW(None::<*const SECURITY_ATTRIBUTES>, true, w!("Local\\BlinkBarSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }

        migrate_legacy_data();
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
        let dpi = GetDpiForSystem();
        let scale = dpi as f32 / 96.0;
        let (mods, vk, follow_cursor) = load_config();
        let index = Arc::new(Mutex::new(Vec::new()));

        UI.with(|u| {
            *u.borrow_mut() = Some(Ui {
                main: HWND::default(),
                search: HWND::default(),
                edit: HWND::default(),
                settings: HWND::default(),
                cap_btn: HWND::default(),
                startup_chk: HWND::default(),
                cursor_chk: HWND::default(),
                follow_cursor,
                tiles: HWND::default(),
                suggest: true,
                font_small: make_font(sc(14, scale), 400),
                status: HWND::default(),
                font_edit: make_font(sc(24, scale), 400),
                font_row: make_font(sc(18, scale), 400),
                font_ui: make_font(sc(15, scale), 400),
                brush_bg: CreateSolidBrush(rgb(32, 32, 38)),
                scale,
                index: index.clone(),
                results: vec![],
                icons: vec![],
                icon_cache: HashMap::new(),
                usage: load_usage(),
                selected: 0,
                mods,
                vk,
                pending: None,
                taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            })
        });
        let (font_edit, font_ui) = ui(|u| (u.font_edit, u.font_ui));

        // classes
        let reg = |name: PCWSTR, proc: WNDPROC, bg: HBRUSH| {
            let wc = WNDCLASSW {
                lpfnWndProc: proc,
                hInstance: hinst,
                lpszClassName: name,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hIcon: app_icon(false),
                hbrBackground: bg,
                ..Default::default()
            };
            RegisterClassW(&wc);
        };
        reg(w!("BlinkBarMain"), Some(main_proc), HBRUSH::default());
        reg(w!("BlinkBarSearch"), Some(search_proc), HBRUSH::default());
        reg(w!("BlinkBarTiles"), Some(tiles_proc), HBRUSH::default());
        reg(
            w!("BlinkBarSettings"),
            Some(settings_proc),
            HBRUSH((COLOR_BTNFACE.0 as isize + 1) as *mut c_void),
        );

        // main hidden window
        let main_wnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BlinkBarMain"),
            w!("BlinkBar"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        )
        .unwrap();
        ui(|u| u.main = main_wnd);

        // search window
        let search_wnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("BlinkBarSearch"),
            w!("BlinkBar Search"),
            WS_POPUP,
            0,
            0,
            sc(WIN_W, scale),
            sc(BAR_H, scale),
            None,
            None,
            Some(hinst),
            None,
        )
        .unwrap();
        let round: i32 = 2; // DWMWCP_ROUND
        let _ = DwmSetWindowAttribute(search_wnd, DWMWINDOWATTRIBUTE(33), &round as *const i32 as *const c_void, 4);
        let edit_h = sc(34, scale);
        let edit_x = sc(PAD + 40, scale);
        let edit = child(
            search_wnd,
            w!("EDIT"),
            "",
            ES_AUTOHSCROLL as u32,
            edit_x,
            (sc(BAR_H, scale) - edit_h) / 2,
            sc(WIN_W, scale) - edit_x - sc(PAD, scale),
            edit_h,
            1,
            hinst,
            font_edit,
        );
        let cue = wide("Search apps...");
        let _ = SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(cue.as_ptr() as isize)));
        let _ = SetWindowSubclass(edit, Some(edit_subclass), 1, 0);
        let tiles_wnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("BlinkBarTiles"),
            w!("BlinkBar Tiles"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(hinst),
            None,
        )
        .unwrap();
        let _ = DwmSetWindowAttribute(tiles_wnd, DWMWINDOWATTRIBUTE(33), &round as *const i32 as *const c_void, 4);
        ui(|u| {
            u.search = search_wnd;
            u.edit = edit;
            u.tiles = tiles_wnd;
        });

        // settings window
        let (sw, sh) = (sc(440, scale), sc(268, scale));
        let settings = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BlinkBarSettings"),
            w!("BlinkBar - Settings"),
            WS_CAPTION | WS_SYSMENU,
            0,
            0,
            sw,
            sh,
            None,
            None,
            Some(hinst),
            None,
        )
        .unwrap();
        let m = |v: i32| sc(v, scale);
        let st = WS_TABSTOP.0;
        child(settings, w!("STATIC"), "Global shortcut to open the search bar:", 0, m(20), m(18), m(380), m(22), 0, hinst, font_ui);
        let cap = child(settings, w!("BUTTON"), "", BS_PUSHBUTTON as u32 | st, m(20), m(46), m(380), m(34), ID_CAPTURE, hinst, font_ui);
        child(settings, w!("STATIC"), "Click the box above, then press the new key combination.", 0, m(20), m(84), m(380), m(20), 0, hinst, font_ui);
        let chk = child(settings, w!("BUTTON"), "Start with Windows", BS_AUTOCHECKBOX as u32 | st, m(20), m(112), m(380), m(24), ID_STARTUP, hinst, font_ui);
        let cchk = child(settings, w!("BUTTON"), "Open on the monitor where the mouse is", BS_AUTOCHECKBOX as u32 | st, m(20), m(140), m(390), m(24), ID_CURSOR, hinst, font_ui);
        let status = child(settings, w!("STATIC"), "", 0, m(20), m(172), m(380), m(40), 0, hinst, font_ui);
        child(settings, w!("BUTTON"), "Save", BS_DEFPUSHBUTTON as u32 | st, m(220), m(218), m(88), m(30), ID_SAVE, hinst, font_ui);
        child(settings, w!("BUTTON"), "Close", BS_PUSHBUTTON as u32 | st, m(316), m(218), m(88), m(30), ID_CLOSE, hinst, font_ui);
        let _ = SetWindowSubclass(cap, Some(capture_subclass), 2, 0);
        // window frame adds to the size: resize so the client area fits
        let mut cr = RECT { left: 0, top: 0, right: sw, bottom: sh };
        let _ = AdjustWindowRect(&mut cr, WS_CAPTION | WS_SYSMENU, false);
        let _ = SetWindowPos(settings, None, 0, 0, cr.right - cr.left, cr.bottom - cr.top, SWP_NOMOVE | SWP_NOZORDER);
        ui(|u| {
            u.settings = settings;
            u.cap_btn = cap;
            u.startup_chk = chk;
            u.cursor_chk = cchk;
            u.status = status;
        });

        tray_icon(true);
        refresh_index(index);

        if RegisterHotKey(Some(main_wnd), HOTKEY_ID, HOT_KEY_MODIFIERS(mods | MOD_NOREPEAT), vk).is_err() {
            open_settings(Some("The shortcut is taken by another app. Choose a different one and press Save."));
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
