//! The File Associations service (Command System / settings): registers GGS as an
//! "open with" application for the file extensions the user picked in Settings, per
//! platform. Windows writes HKCU ProgIds plus the RegisteredApplications capability
//! entry (Win10/11's signed UserChoice means a third-party app cannot silently force
//! the *default* - it registers into the "Open with" list and Default Apps, where one
//! confirmation makes it the default). Linux maps each extension to a custom MIME
//! type and writes the desktop entry, the MIME package and `mimeapps.list`. macOS
//! offers no runtime registration - associations are declared at bundle time and
//! chosen in Finder: the file types come from `bundle.fileAssociations`, and
//! `src-tauri/Info.plist` (which merges after them and replaces their generated
//! `CFBundleDocumentTypes`) mirrors them plus declares `public.folder`, the Finder
//! folder right-click's "Open With → Git Graph Studio" (cmd_assoc's tests guard the
//! mirror; the handoff itself is lib.rs's `handle_opened`).
//!
//! The same file owns the Explorer context-menu entry (`context_menu_apply`): the
//! "Open with Git Graph Studio" verb Zed's Windows 10 install writes - static shell
//! verbs under HKCU, no admin rights, no shell-extension DLL - and the taskbar's
//! right-click jump list (`jump_list_apply`): the recent folders as launch tasks and
//! the blank "New Window" task, written through `ICustomDestinationList`.

use serde::Serialize;

/// One entry of the extension catalogue the Settings dialog shows: the extension
/// without the dot, the MIME type Linux registers for it, and whether it is checked
/// by default (the formats GGS is built around: the CAN traces, the viewers).
#[derive(Serialize)]
pub struct AssocExt {
    pub ext: String,
    pub mime: String,
    pub recommended: bool,
}

/// The catalogue, shared by every platform; `mime` only matters on Linux.
const CATALOG: &[(&str, &str, bool)] = &[
    ("blf", "application/x-vector-blf", true),
    ("asc", "application/x-vector-asc", true),
    ("dbc", "application/x-vector-dbc", true),
    ("bin", "application/octet-stream", true),
    ("hex", "application/x-hex", true),
    ("dmp", "application/x-minidump", true),
    ("mdmp", "application/x-minidump", true),
    ("elf", "application/x-elf", true),
    ("axf", "application/x-elf", true),
    ("map", "text/plain", true),
    ("dts", "text/x-dts", true),
    ("dtsi", "text/x-dts", true),
    ("dtb", "application/x-dtb", true),
    ("ihex", "application/x-hex", true),
    ("srec", "application/x-srec", true),
    ("s19", "application/x-srec", true),
    ("s28", "application/x-srec", true),
    ("s37", "application/x-srec", true),
    ("mot", "application/x-srec", true),
    ("uf2", "application/x-uf2", true),
    ("svd", "application/xml", true),
    ("config", "text/plain", true),
    ("kconfig", "text/plain", true),
    ("defconfig", "text/plain", true),
    ("itb", "application/x-uboot-fit", true),
    ("its", "text/x-dts", true),
    ("mf4", "application/x-asam-mdf", true),
    ("mdf", "application/x-asam-mdf", true),
    ("a2l", "text/x-asap2", true),
    ("plist", "application/x-plist", true),
    ("pcap", "application/vnd.tcpdump.pcap", false),
    ("pcapng", "application/x-pcapng", false),
    ("cap", "application/vnd.tcpdump.pcap", false),
    ("log", "text/plain", false),
    ("md", "text/markdown", false),
    ("json", "application/json", false),
    ("xml", "application/xml", false),
    ("yaml", "application/yaml", false),
    ("yml", "application/yaml", false),
    ("toml", "application/toml", false),
    ("ini", "text/plain", false),
    ("cfg", "text/plain", false),
    ("csv", "text/csv", false),
    ("txt", "text/plain", false),
    ("diff", "text/x-diff", false),
    ("patch", "text/x-diff", false),
    ("c", "text/x-c", false),
    ("h", "text/x-c", false),
    ("cpp", "text/x-c++", false),
    ("hpp", "text/x-c++", false),
    ("rs", "text/x-rust", false),
    ("ts", "text/typescript", false),
    ("js", "text/javascript", false),
    ("py", "text/x-python", false),
];

/// The extension catalogue the Settings dialog renders; `recommended` entries are
/// checked by default.
#[tauri::command]
pub fn assoc_list_defaults() -> Vec<AssocExt> {
    CATALOG
        .iter()
        .map(|(ext, mime, recommended)| AssocExt {
            ext: (*ext).to_string(),
            mime: (*mime).to_string(),
            recommended: *recommended,
        })
        .collect()
}

/// What `assoc_apply` reports back: a message key the frontend resolves with `t()`
/// plus a platform detail line.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssocResult {
    pub message_key: String,
    pub detail: String,
}

/// Make the given extensions (no leading dot) the ones GGS is registered to open, and
/// unregister any catalogue extension that is not in the list. Idempotent.
#[tauri::command]
pub fn assoc_apply(extensions: Vec<String>) -> Result<AssocResult, String> {
    // Only catalogue extensions, normalised: the settings file is hand-editable, so a
    // stray entry must not reach the platform registration.
    let selected: Vec<String> = extensions
        .into_iter()
        .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| CATALOG.iter().any(|(c, _, _)| c == e))
        .collect();
    #[cfg(target_os = "windows")]
    return windows_impl::apply(&selected).map(|()| AssocResult {
        message_key: "assoc.applied.windows".into(),
        detail: String::new(),
    });
    #[cfg(target_os = "linux")]
    return apply_linux(&selected).map(|detail| AssocResult {
        message_key: "assoc.applied.linux".into(),
        detail,
    });
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = selected;
        Ok(AssocResult {
            message_key: "assoc.applied.macos".into(),
            detail: String::new(),
        })
    }
}

/// Append one directory to a `;`-joined PATH value, idempotently and case-insensitively
/// (Windows PATH is case-insensitive; an upgrade must not grow a duplicate entry). An empty
/// current value yields the directory alone.
///
/// Only the Windows runtime and the test target compile it: every non-test caller sits in
/// `user_path_apply`'s `#[cfg(windows)]` half, and on the other platforms the lib target
/// would fail `clippy -D warnings` with dead_code (the deb leg's CI run of 2026-09-23).
#[cfg(any(target_os = "windows", test))]
pub(crate) fn append_path_entry(current: &str, dir: &str) -> String {
    if dir.is_empty() {
        return current.to_owned();
    }
    if current
        .split(';')
        .any(|entry| entry.trim().eq_ignore_ascii_case(dir))
    {
        return current.to_owned();
    }
    if current.trim().is_empty() {
        dir.to_owned()
    } else {
        format!("{current};{dir}")
    }
}

/// Append the running executable's directory to the user's PATH (HKCU\Environment), so the
/// bundled `ggs` launcher is reachable from any terminal - VS Code's `code` equivalent.
/// Idempotent, re-applied at every boot beside the Explorer verb: the NSIS hooks no longer
/// write PATH (an NSIS `ReadRegStr` is string-length limited, and a user PATH past that
/// limit once read back empty - the hook's "Path was empty" branch then wrote the install
/// directory alone, wiping the variable; 2026-09-23). No length limits here, and the
/// value's type (REG_EXPAND_SZ, the customary Path type) is preserved. Windows only.
pub fn user_path_apply() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use winreg::enums::{RegType, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
        use winreg::{RegKey, RegValue};

        let dir = std::env::current_exe()
            .map_err(|e| format!("current_exe: {e}"))?
            .parent()
            .ok_or_else(|| "current_exe has no parent directory".to_owned())?
            .to_string_lossy()
            .into_owned();

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let environment = hkcu
            .open_subkey_with_flags("Environment", KEY_READ | KEY_WRITE)
            .or_else(|_| hkcu.create_subkey("Environment").map(|(key, _)| key))
            .map_err(|e| format!("open HKCU\\Environment: {e}"))?;
        let current: String = environment.get_value("Path").unwrap_or_default();
        let updated = append_path_entry(&current, &dir);
        if updated == current {
            return Ok(()); // already on the PATH
        }
        // Preserve the existing value's type - REG_EXPAND_SZ for a Path that spells
        // %USERPROFILE%-style entries, REG_SZ for one that never did.
        let vtype = environment
            .enum_values()
            .filter_map(Result::ok)
            .find(|(name, _)| name == "Path")
            .map(|(_, value)| value.vtype)
            .unwrap_or(RegType::REG_EXPAND_SZ);
        let bytes: Vec<u8> = updated
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        environment
            .set_raw_value("Path", &RegValue { bytes, vtype })
            .map_err(|e| format!("write HKCU\\Environment\\Path: {e}"))?;
        // Already-running terminals keep their PATH; this makes new explorer-spawned ones
        // see it without a logoff.
        windows_impl::broadcast_environment_change();
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(()) // the deb/rpm packages install /usr/bin/ggs instead
    }
}

/// Add or remove the file manager's "Open with Git Graph Studio" right-click entry.
/// - Windows: static shell verbs under per-user HKCU classes (no admin rights, no
///   shell-extension DLL; Windows 11 lists it under "Show more options", like VS Code).
/// - macOS: Finder Quick Action `.workflow` under `~/Library/Services/`, which puts the
///   item on Finder's folder and file right-click menus (Quick Actions / Services) —
///   `CFBundleDocumentTypes` alone does not add an "Open With" entry on macOS folders.
/// The label is the localized title the menu should show, resolved by the caller; other
/// platforms report an explanatory no-op. Idempotent, and re-applied at every boot by
/// the frontend, so the entry always points at the installed app's current path.
#[tauri::command]
pub fn context_menu_apply(on: bool, label: String) -> Result<AssocResult, String> {
    #[cfg(target_os = "windows")]
    {
        let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        let classes = windows_impl::create_key(&hkcu, "Software\\Classes", "")?;
        windows_impl::apply_context_menu(&classes, on, &label)?;
        Ok(AssocResult {
            message_key: if on {
                "contextmenu.applied.on".into()
            } else {
                "contextmenu.applied.off".into()
            },
            detail: String::new(),
        })
    }
    #[cfg(target_os = "macos")]
    {
        macos_impl::apply_context_menu(on, &label)?;
        Ok(AssocResult {
            message_key: if on {
                "contextmenu.applied.on".into()
            } else {
                "contextmenu.applied.off".into()
            },
            detail: String::new(),
        })
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (on, label);
        Ok(AssocResult {
            message_key: "contextmenu.applied.unsupported".into(),
            detail: String::new(),
        })
    }
}

/* ---------- The taskbar jump list (Windows) ---------- */

/// How many recent folders the jump list carries — the shell's own ten-slot budget
/// (the `BeginList` minimum) keeps room for the separator and the New Window task.
const JUMP_LIST_FOLDER_MAX: usize = 9;

/// One entry the taskbar's right-click jump list shows: a task the shell launches —
/// this app's executable with arguments, exactly a `ggs <arguments>` launch — or the
/// separator line between the recents and the New Window task.
#[derive(Debug, PartialEq, Eq)]
pub enum JumpListItem {
    Task(JumpTask),
    Separator,
}

/// One launch task: the label (`PKEY_Title`), the infotip (`IShellLinkW::SetDescription`)
/// and the arguments this app starts with.
#[derive(Debug, PartialEq, Eq)]
pub struct JumpTask {
    pub title: String,
    pub description: String,
    pub arguments: String,
}

/// The jump list's items, in order: every recent folder as a task — the folder's own
/// name the label, the full path the infotip, and the quoted path the argument (the
/// folder opens exactly as a `ggs <folder>` launch does) — then a separator, then the
/// blank `--new-window` task. `folders` arrives most-recent-first (the frontend's
/// `recentFolders()`), trimmed to [`JUMP_LIST_FOLDER_MAX`]. Pure, so every platform's
/// tests pin the shape; the shell application is the Windows half below.
pub fn jump_items(folders: &[String], new_window_label: &str) -> Vec<JumpListItem> {
    let mut items = Vec::new();
    for folder in folders.iter().take(JUMP_LIST_FOLDER_MAX) {
        let trimmed = folder.trim_end_matches(['/', '\\']);
        if trimmed.is_empty() {
            continue;
        }
        let name = trimmed
            .rsplit(['/', '\\'])
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(trimmed);
        items.push(JumpListItem::Task(JumpTask {
            title: name.to_owned(),
            description: trimmed.to_owned(),
            arguments: format!("\"{trimmed}\""),
        }));
    }
    if !items.is_empty() {
        items.push(JumpListItem::Separator);
    }
    items.push(JumpListItem::Task(JumpTask {
        title: new_window_label.to_owned(),
        description: String::new(),
        arguments: "--new-window".to_owned(),
    }));
    items
}

/// The taskbar's right-click jump list: the recent folders as launch tasks (each one
/// opens that folder, exactly a `ggs <folder>` launch) and the blank "New Window" task
/// (`--new-window`, whose window skips the remembered-folder restore). `folders` is the
/// frontend's own recents (`state.syncJumpList`, applied at every folder open/close, at
/// boot and when the user clears them); `new_window_label` is the display language's
/// label, resolved frontend-side like `context_menu_apply`'s. The list replaces itself
/// wholesale on every apply — the shell keeps whatever the user pinned on top. Every
/// other platform answers nothing: macOS the Dock menu (`cmd_app::dock_menu`), Linux
/// the desktop entry.
#[tauri::command]
pub fn jump_list_apply(folders: Vec<String>, new_window_label: String) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        jump_list::apply(&folders, &new_window_label)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (folders, new_window_label);
        Ok(())
    }
}

/* ---------- Windows: the jump list's shell application ---------- */

#[cfg(target_os = "windows")]
mod jump_list {
    use super::JumpListItem;
    use windows::core::{Interface, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, VARIANT_BOOL};
    use windows::Win32::Storage::EnhancedStorage::{
        PKEY_AppUserModel_IsDestListSeparator, PKEY_Title,
    };
    use windows::Win32::System::Com::StructuredStorage::{
        PROPVARIANT, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::System::Variant::{VT_BOOL, VT_LPWSTR};
    use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows::Win32::UI::Shell::{
        DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW, ShellLink,
    };

    /// CoInitializeEx's own pairing: a thread whose apartment was already up in another
    /// mode (the event loop's) is used as found and never uninitialized.
    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// A `VT_LPWSTR` PROPVARIANT over a `CoTaskMemAlloc`'d copy of `text`. The property
    /// store's `SetValue` takes ownership, and the shell frees it through
    /// `PropVariantClear` — which releases exactly this allocator's memory.
    unsafe fn propvariant_string(text: &str) -> Result<PROPVARIANT, String> {
        let chars: Vec<u16> = wide(text);
        let bytes = chars.len() * core::mem::size_of::<u16>();
        let ptr = CoTaskMemAlloc(bytes) as *mut u16;
        if ptr.is_null() {
            return Err("jump list: out of memory".to_owned());
        }
        std::ptr::copy_nonoverlapping(chars.as_ptr(), ptr, chars.len());
        let mut value = PROPVARIANT::default();
        value.Anonymous.Anonymous = core::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
            vt: VT_LPWSTR,
            Anonymous: PROPVARIANT_0_0_0 {
                pwszVal: PWSTR(ptr),
            },
            ..Default::default()
        });
        Ok(value)
    }

    /// The `VT_BOOL` PROPVARIANT the separator line's property is.
    unsafe fn propvariant_bool(value: bool) -> PROPVARIANT {
        let mut pv = PROPVARIANT::default();
        pv.Anonymous.Anonymous = core::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
            vt: VT_BOOL,
            Anonymous: PROPVARIANT_0_0_0 {
                boolVal: VARIANT_BOOL::from(value),
            },
            ..Default::default()
        });
        pv
    }

    /// Build the task list and hand it to the shell: `ICustomDestinationList`'s user
    /// tasks, replaced wholesale on every apply and committed atomically, so the
    /// taskbar never sees a half-written list. A failure is an `Err` string — the
    /// frontend swallows it, the jump list just staying stale.
    pub(super) fn apply(folders: &[String], new_window_label: &str) -> Result<(), String> {
        let items = super::jump_items(folders, new_window_label);
        let exe = std::env::current_exe()
            .map_err(|e| format!("jump list: locate this app's executable: {e}"))?;
        let exe_w = wide(&exe.display().to_string());

        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if hr.is_err() && hr != RPC_E_CHANGED_MODE {
                return Err(format!("jump list: COM init: {hr}"));
            }
            let _com = ComGuard(hr.is_ok());
            let list: ICustomDestinationList =
                CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("jump list: the destination list: {e}"))?;
            // The removed-items answer we drop: nothing here pins, so the shell has
            // nothing of ours to subtract.
            let mut min_slots = 0u32;
            let _: IObjectArray = list
                .BeginList(&mut min_slots)
                .map_err(|e| format!("jump list: begin: {e}"))?;
            let collection: IObjectCollection =
                CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("jump list: the task collection: {e}"))?;
            for item in items {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("jump list: a task link: {e}"))?;
                match &item {
                    JumpListItem::Task(task) => {
                        let args_w = wide(&task.arguments);
                        link.SetPath(PCWSTR(exe_w.as_ptr()))
                            .map_err(|e| format!("jump list: the app path: {e}"))?;
                        link.SetArguments(PCWSTR(args_w.as_ptr()))
                            .map_err(|e| format!("jump list: the task arguments: {e}"))?;
                        link.SetIconLocation(PCWSTR(exe_w.as_ptr()), 0)
                            .map_err(|e| format!("jump list: the task icon: {e}"))?;
                        if !task.description.is_empty() {
                            let description_w = wide(&task.description);
                            link.SetDescription(PCWSTR(description_w.as_ptr()))
                                .map_err(|e| format!("jump list: the task tip: {e}"))?;
                        }
                        let store: IPropertyStore = link
                            .cast()
                            .map_err(|e| format!("jump list: the task store: {e}"))?;
                        let title = propvariant_string(&task.title)?;
                        store
                            .SetValue(&PKEY_Title, &title)
                            .map_err(|e| format!("jump list: the task title: {e}"))?;
                        store
                            .Commit()
                            .map_err(|e| format!("jump list: the task store commit: {e}"))?;
                        let object: windows::core::IUnknown = link
                            .cast()
                            .map_err(|e| format!("jump list: the task object: {e}"))?;
                        collection
                            .AddObject(&object)
                            .map_err(|e| format!("jump list: add the task: {e}"))?;
                    }
                    JumpListItem::Separator => {
                        let store: IPropertyStore = link
                            .cast()
                            .map_err(|e| format!("jump list: the separator store: {e}"))?;
                        store
                            .SetValue(
                                &PKEY_AppUserModel_IsDestListSeparator,
                                &propvariant_bool(true),
                            )
                            .map_err(|e| format!("jump list: the separator flag: {e}"))?;
                        store
                            .Commit()
                            .map_err(|e| format!("jump list: the separator commit: {e}"))?;
                        let object: windows::core::IUnknown = link
                            .cast()
                            .map_err(|e| format!("jump list: the separator object: {e}"))?;
                        collection
                            .AddObject(&object)
                            .map_err(|e| format!("jump list: add the separator: {e}"))?;
                    }
                }
            }
            list.AddUserTasks(&collection)
                .map_err(|e| format!("jump list: the user tasks: {e}"))?;
            list.CommitList()
                .map_err(|e| format!("jump list: commit: {e}"))?;
        }
        Ok(())
    }
}

/* ---------- Windows: HKCU ProgIds + RegisteredApplications ---------- */

#[cfg(target_os = "windows")]
mod windows_impl {
    use super::CATALOG;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    use winreg::RegKey;

    /// Tell the shell the environment changed (WM_SETTINGCHANGE on "Environment"), so new
    /// explorer-spawned terminals see an updated PATH without a logoff.
    pub(super) fn broadcast_environment_change() {
        extern "system" {
            fn SendMessageTimeoutW(
                hwnd: isize,
                msg: u32,
                wparam: usize,
                lparam: *const u16,
                flags: u32,
                timeout: u32,
                result: *mut usize,
            ) -> isize;
        }
        let environment: Vec<u16> = "Environment\u{0}".encode_utf16().collect();
        let mut result = 0usize;
        // HWND_BROADCAST, WM_SETTINGCHANGE, SMTO_ABORTIFHUNG, 5000 ms.
        unsafe {
            SendMessageTimeoutW(
                0xffff,
                0x001A,
                0,
                environment.as_ptr(),
                0x0002,
                5000,
                &mut result,
            );
        }
    }

    const PROGID_PREFIX: &str = "GGS.";
    const APP_NAME: &str = "Git Graph Studio";
    const CAPABILITIES_PATH: &str = "Software\\Git Graph Studio\\Capabilities";

    fn progid(ext: &str) -> String {
        format!("{PROGID_PREFIX}{ext}.1")
    }

    /// The Explorer context-menu verb's key name under `<target>\shell`: a fixed id (the
    /// display title is the key's default value, so re-applying with a new language
    /// re-titles it), ours alone to create and delete.
    pub const CONTEXT_VERB: &str = "GitGraphStudio";
    /// The targets the verb is registered for, each with the placeholder its command
    /// receives: `%1` on `*`, `Directory` and `Drive` (the exact clicked file, folder or
    /// drive — `%V` on `Directory` can fall back to the parent/working directory in some
    /// Explorer views), and `%V` on `Directory\Background` (a background click has no `%1`
    /// at all — `%V` is the folder the user right-clicked inside).
    pub const CONTEXT_TARGETS: &[(&str, &str)] = &[
        ("*", "%1"),
        ("Directory", "%1"),
        ("Directory\\Background", "%V"),
        ("Drive", "%1"),
    ];

    /// Register (`on`) or remove the context-menu verbs under `classes` (the real HKCU
    /// `Software\Classes`, or a test key). Removal deletes only the verb's own subtree -
    /// `<target>\shell` is shared with every other application's verbs and stays.
    pub fn apply_context_menu(classes: &RegKey, on: bool, label: &str) -> Result<(), String> {
        for (target, argument) in CONTEXT_TARGETS {
            let verb = format!("{target}\\shell\\{CONTEXT_VERB}");
            if on {
                let exe = std::env::current_exe()
                    .map_err(|e| e.to_string())?
                    .to_string_lossy()
                    .into_owned();
                let verb_key = create_key(classes, &verb, label)?;
                // Explorer reads the menu icon from the `Icon` REG_SZ value on the verb
                // key itself (not a subkey); remove any stale `Icon` subkey left by older
                // builds.
                let _ = classes.delete_subkey_all(format!("{verb}\\Icon"));
                verb_key
                    .set_value("Icon", &exe)
                    .map_err(|e| format!("registry Icon {verb}: {e}"))?;
                let command = create_key(classes, &format!("{verb}\\command"), "")?;
                command
                    .set_value("", &format!("\"{exe}\" \"{argument}\""))
                    .map_err(|e| format!("registry command {verb}: {e}"))?;
            } else {
                let _ = classes.delete_subkey_all(&verb);
            }
        }
        Ok(())
    }

    pub fn create_key(parent: &RegKey, path: &str, default: &str) -> Result<RegKey, String> {
        let (key, _) = parent
            .create_subkey(path)
            .map_err(|e| format!("registry create {path}: {e}"))?;
        if !default.is_empty() {
            key.set_value("", &default)
                .map_err(|e| format!("registry default {path}: {e}"))?;
        }
        Ok(key)
    }

    /// Register (`on`) or remove one extension's ProgId and its `OpenWithProgids` entry.
    /// Unregistering only deletes *our* value from `.{ext}` - other applications'
    /// entries there are theirs; the key itself goes only when empty.
    pub fn apply_extension(classes: &RegKey, ext: &str, on: bool) -> Result<(), String> {
        let id = progid(ext);
        if on {
            let exe = std::env::current_exe()
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .into_owned();
            let progid_key = create_key(classes, &id, &format!("{APP_NAME} {ext} file"))?;
            progid_key
                .set_value("", &format!("{APP_NAME} {ext} file"))
                .map_err(|e| format!("registry default {id}: {e}"))?;
            let icon = create_key(classes, &format!("{id}\\DefaultIcon"), "")?;
            icon.set_value("", &exe)
                .map_err(|e| format!("registry DefaultIcon: {e}"))?;
            let command = create_key(classes, &format!("{id}\\shell\\open\\command"), "")?;
            command
                .set_value("", &format!("\"{exe}\" \"%1\""))
                .map_err(|e| format!("registry command: {e}"))?;
            let ext_key = classes
                .open_subkey_with_flags(format!(".{ext}"), KEY_SET_VALUE)
                .or_else(|_| classes.create_subkey(format!(".{ext}")).map(|(k, _)| k))
                .map_err(|e| format!("registry .{ext}: {e}"))?;
            ext_key
                .set_value(&id, &"")
                .map_err(|e| format!("registry OpenWithProgids: {e}"))?;
        } else {
            if let Ok(ext_key) = classes.open_subkey_with_flags(format!(".{ext}"), KEY_SET_VALUE) {
                let _ = ext_key.delete_value(&id);
                // ERROR_KEY_REFERENCED_MISSING etc. are fine; an empty key leaves quietly.
                let _ = classes.delete_subkey(format!(".{ext}"));
            }
            for sub in [
                "shell\\open\\command",
                "shell\\open",
                "shell",
                "DefaultIcon",
            ] {
                let _ = classes.delete_subkey(format!("{id}\\{sub}"));
            }
            let _ = classes.delete_subkey(&id);
        }
        Ok(())
    }

    /// The full registration against the real HKCU: per-extension ProgIds plus the
    /// RegisteredApplications capability entry (Default Apps lists exactly the
    /// selection, so unchecking an extension also withdraws it there).
    pub fn apply(selected: &[String]) -> Result<(), String> {
        let hkcu = &RegKey::predef(HKEY_CURRENT_USER);
        let classes = create_key(hkcu, "Software\\Classes", "")?;
        for (ext, _, _) in CATALOG {
            apply_extension(&classes, ext, selected.iter().any(|s| s == ext))?;
        }
        let capabilities = create_key(hkcu, CAPABILITIES_PATH, "")?;
        capabilities
            .set_value("ApplicationName", &APP_NAME)
            .map_err(|e| format!("registry ApplicationName: {e}"))?;
        capabilities
            .set_value(
                "ApplicationDescription",
                &"Git Graph Studio - repositories, editors, viewers and the CAN Trace Analyzer",
            )
            .map_err(|e| format!("registry ApplicationDescription: {e}"))?;
        let file_assocs = create_key(&capabilities, "FileAssociations", "")?;
        // The previous selection's entries go first - a re-apply with fewer extensions
        // must not leave a stale capability pointing at a removed ProgId.
        for (name, _) in file_assocs.enum_values().flatten() {
            let _ = file_assocs.delete_value(name);
        }
        for ext in selected {
            file_assocs
                .set_value(format!(".{ext}"), &progid(ext))
                .map_err(|e| format!("registry FileAssociations: {e}"))?;
        }
        let registered = create_key(hkcu, "Software\\RegisteredApplications", "")?;
        registered
            .set_value(APP_NAME, &CAPABILITIES_PATH)
            .map_err(|e| format!("registry RegisteredApplications: {e}"))?;
        Ok(())
    }
}

/* ---------- Linux: desktop entry, MIME package, mimeapps.list ---------- */

#[cfg(target_os = "linux")]
mod linux_impl {
    use std::path::Path;

    /// Rewrite `mimeapps.list`'s `[Default Applications]` so it contains exactly the
    /// selected GGS MIME types (unchecking an extension must remove its default, not
    /// just stop mentioning it).
    fn set_mime_defaults(
        config: &Path,
        selected: &[String],
        desktop_id: &str,
    ) -> Result<(), String> {
        let list = config.join("mimeapps.list");
        let existing = std::fs::read_to_string(&list).unwrap_or_default();
        let mut lines: Vec<String> = Vec::new();
        let mut in_defaults = false;
        let mut seen_defaults = false;
        for line in existing.lines() {
            if line.starts_with('[') {
                if in_defaults {
                    for ext in selected {
                        lines.push(format!("application/x-ggs-{ext}={desktop_id}"));
                    }
                }
                in_defaults = line == "[Default Applications]";
                if in_defaults {
                    seen_defaults = true;
                }
                lines.push(line.to_string());
            } else if !in_defaults || !line.starts_with("application/x-ggs-") {
                lines.push(line.to_string());
            }
        }
        if !seen_defaults {
            lines.push("[Default Applications]".into());
            for ext in selected {
                lines.push(format!("application/x-ggs-{ext}={desktop_id}"));
            }
        }
        std::fs::write(&list, lines.join("\n") + "\n").map_err(|e| format!("mimeapps.list: {e}"))
    }

    /// The whole Linux registration under `data`/`config` (XDG data / config dirs;
    /// the tests pass temp dirs): the `ggs.desktop` entry, the MIME package mapping
    /// every catalogued extension, and the per-user defaults.
    pub fn apply(selected: &[String], data: &Path, config: &Path) -> Result<String, String> {
        let apps = data.join("applications");
        let mime_packages = data.join("mime/packages");
        for dir in [apps.as_path(), mime_packages.as_path(), config] {
            std::fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
        }

        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mimetypes: Vec<String> = selected
            .iter()
            .map(|e| format!("application/x-ggs-{e}"))
            .collect();
        let desktop = format!(
			"[Desktop Entry]\nType=Application\nName=Git Graph Studio\nExec={} %f\nTerminal=false\nNoDisplay=true\nMimeType={}\n",
			exe.to_string_lossy(),
			mimetypes.join(";")
		);
        std::fs::write(apps.join("ggs.desktop"), desktop)
            .map_err(|e| format!("ggs.desktop: {e}"))?;

        // Every catalogued extension gets a MIME type and a glob; unselected ones
        // simply have no default entry in mimeapps.list.
        let mut package = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<mime-info xmlns=\"http://www.freedesktop.org/standards/shared-mime-info\">\n");
        for (ext, _, _) in super::CATALOG {
            package.push_str(&format!("\t<mime-type type=\"application/x-ggs-{ext}\">\n\t\t<comment>Git Graph Studio {ext} file</comment>\n\t\t<glob pattern=\"*.{ext}\"/>\n\t</mime-type>\n"));
        }
        package.push_str("</mime-info>\n");
        std::fs::write(mime_packages.join("ggs.xml"), package)
            .map_err(|e| format!("ggs.xml: {e}"))?;

        set_mime_defaults(config, selected, "ggs.desktop")?;

        // Refresh the caches when the tools exist; a missing one is not an error.
        let _ = std::process::Command::new("update-mime-database")
            .arg(mime_packages.parent().unwrap())
            .status();
        let _ = std::process::Command::new("update-desktop-database")
            .arg(&apps)
            .status();
        Ok(format!("{} extension(s)", selected.len()))
    }
}

#[cfg(target_os = "linux")]
fn apply_linux(selected: &[String]) -> Result<String, String> {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    let data = std::env::var("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::Path::new(&home).join(".local/share"));
    let config = std::env::var("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::Path::new(&home).join(".config"));
    linux_impl::apply(selected, &data, &config)
}

/* ---------- macOS: Finder Quick Action (.workflow in ~/Library/Services) ---------- */

#[cfg(any(target_os = "macos", test))]
mod macos_impl {
    use std::path::{Path, PathBuf};

    /// Identifier stamped into `Info.plist` of the Quick Action bundle we own, so toggling
    /// the setting off or changing display language removes only our workflow and never
    /// touches unrelated user workflows in `~/Library/Services`.
    pub const WORKFLOW_BUNDLE_ID: &str = "com.gitgraph.studio.finder-quick-action";

    fn xml_escape(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for ch in text.chars() {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&apos;"),
                _ => out.push(ch),
            }
        }
        out
    }

    fn shell_single_quote(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }

    fn sanitize_workflow_name(label: &str) -> String {
        let cleaned: String = label
            .trim()
            .chars()
            .map(|c| match c {
                '/' | ':' | '\0' => ' ',
                _ => c,
            })
            .collect();
        if cleaned.is_empty() {
            "Open with Git Graph Studio".to_owned()
        } else {
            cleaned
        }
    }

    /// Locate the enclosing `.app` bundle when `exe` sits at `<App>.app/Contents/MacOS/<bin>`.
    fn app_bundle_for(exe: &Path) -> Option<PathBuf> {
        let bundle = exe.parent()?.parent()?.parent()?;
        if bundle
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        {
            Some(bundle.to_path_buf())
        } else {
            None
        }
    }

    /// Shell command embedded in `document.wflow`'s Run Shell Script action.
    /// Packaged `.app` launches use `open -a` so macOS delivers `RunEvent::Opened` (which
    /// opens in-place on an empty window or spawns a sibling window when occupied); dev
    /// binaries launch directly in the background.
    fn workflow_shell_command(exe: &Path) -> String {
        if let Some(bundle) = app_bundle_for(exe) {
            let quoted = shell_single_quote(&bundle.to_string_lossy());
            format!("for item in \"$@\"; do\n  open -a {quoted} \"$item\"\ndone\n")
        } else {
            let quoted = shell_single_quote(&exe.to_string_lossy());
            format!("for item in \"$@\"; do\n  {quoted} \"$item\" >/dev/null 2>&1 &\ndone\n")
        }
    }

    /// `Contents/Info.plist` for the Finder Service `.workflow`.
    /// Deliberately omits `NSIconName` / `NSBackgroundColorName`: on macOS 13–15, setting
    /// `NSIconName` classifies the bundle as a Quick Action (hidden under Quick Actions
    /// and often disabled until manually enabled in System Settings) while conflicting
    /// with `com.apple.Automator.servicesMenu` in `document.wflow`. Without `NSIconName`,
    /// macOS registers it as a standard Finder Service enabled by default.
    fn info_plist_xml(label: &str) -> String {
        let escaped_label = xml_escape(label);
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleIdentifier</key>
	<string>{WORKFLOW_BUNDLE_ID}</string>
	<key>NSServices</key>
	<array>
		<dict>
			<key>NSMenuItem</key>
			<dict>
				<key>default</key>
				<string>{escaped_label}</string>
			</dict>
			<key>NSMessage</key>
			<string>runWorkflowAsService</string>
			<key>NSRequiredContext</key>
			<dict>
				<key>NSApplicationIdentifier</key>
				<string>com.apple.finder</string>
			</dict>
			<key>NSSendFileTypes</key>
			<array>
				<string>public.folder</string>
				<string>public.item</string>
			</array>
		</dict>
	</array>
</dict>
</plist>
"#
        )
    }

    fn document_wflow_xml(command: &str) -> String {
        let escaped_cmd = xml_escape(command);
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>AMApplicationBuild</key>
	<string>521.1</string>
	<key>AMApplicationVersion</key>
	<string>2.10</string>
	<key>AMDocumentVersion</key>
	<string>2</string>
	<key>actions</key>
	<array>
		<dict>
			<key>action</key>
			<dict>
				<key>AMAccepts</key>
				<dict>
					<key>Container</key>
					<string>List</string>
					<key>Optional</key>
					<true/>
					<key>Types</key>
					<array>
						<string>com.apple.cocoa.path</string>
					</array>
				</dict>
				<key>AMActionVersion</key>
				<string>2.0.3</string>
				<key>AMApplication</key>
				<array>
					<string>Automator</string>
				</array>
				<key>ActionBundlePath</key>
				<string>/System/Library/Automator/Run Shell Script.action</string>
				<key>ActionName</key>
				<string>Run Shell Script</string>
				<key>ActionParameters</key>
				<dict>
					<key>COMMAND_STRING</key>
					<string>{escaped_cmd}</string>
					<key>CheckedForUserDefaultShell</key>
					<true/>
					<key>inputMethod</key>
					<integer>1</integer>
					<key>shell</key>
					<string>/bin/bash</string>
					<key>source</key>
					<string></string>
				</dict>
				<key>BundleIdentifier</key>
				<string>com.apple.RunShellScript</string>
				<key>CFBundleVersion</key>
				<string>2.0.3</string>
				<key>CanShowSelectedItemsWhenRun</key>
				<false/>
				<key>CanShowWhenRun</key>
				<true/>
				<key>Category</key>
				<array>
					<string>AMCategoryUtilities</string>
				</array>
				<key>Class Name</key>
				<string>RunShellScriptAction</string>
				<key>InputUUID</key>
				<string>E4A7C2F1-6B3D-4A9E-9F12-1048A7C3D501</string>
				<key>OutputUUID</key>
				<string>F5B8D302-7C4E-4BA0-A023-2159B8D4E602</string>
				<key>UUID</key>
				<string>06C9E413-8D5F-4CB1-B134-326AC9E5F703</string>
				<key>UnlockPlugin</key>
				<false/>
				<key>arguments</key>
				<dict/>
				<key>isViewVisible</key>
				<integer>1</integer>
				<key>location</key>
				<string>309.500000:253.000000</string>
				<key>nibPath</key>
				<string>/System/Library/Automator/Run Shell Script.action/Contents/Resources/English.lproj/main.nib</string>
			</dict>
			<key>isViewVisible</key>
			<integer>1</integer>
		</dict>
	</array>
	<key>connectors</key>
	<dict/>
	<key>workflowMetaData</key>
	<dict>
		<key>serviceApplicationBundleID</key>
		<string>com.apple.finder</string>
		<key>serviceApplicationPath</key>
		<string>/System/Library/CoreServices/Finder.app</string>
		<key>serviceInputTypeIdentifier</key>
		<string>com.apple.Automator.fileSystemObject</string>
		<key>serviceOutputTypeIdentifier</key>
		<string>com.apple.Automator.nothing</string>
		<key>serviceProcessesInput</key>
		<integer>0</integer>
		<key>workflowTypeIdentifier</key>
		<string>com.apple.Automator.servicesMenu</string>
	</dict>
</dict>
</plist>
"#
        )
    }

    fn is_managed_workflow(path: &Path) -> bool {
        let info = path.join("Contents/Info.plist");
        std::fs::read_to_string(info)
            .map(|text| text.contains(WORKFLOW_BUNDLE_ID))
            .unwrap_or(false)
    }

    /// Write or remove the Finder Service `.workflow` under `services_dir`.
    /// Any previously written GGS workflow under a different localized name is cleaned up
    /// so switching display language never leaves duplicate Finder menu entries.
    /// Returns `true` when any file on disk was created, updated, or removed.
    pub fn apply_context_menu_in(
        services_dir: &Path,
        on: bool,
        label: &str,
        exe: &Path,
    ) -> Result<bool, String> {
        let target_name = format!("{}.workflow", sanitize_workflow_name(label));
        let target_dir = services_dir.join(&target_name);
        let mut changed = false;

        if let Ok(entries) = std::fs::read_dir(services_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("workflow"))
                    && is_managed_workflow(&path)
                    && (!on || path != target_dir)
                    && std::fs::remove_dir_all(&path).is_ok()
                {
                    changed = true;
                }
            }
        }

        if !on {
            return Ok(changed);
        }

        let contents = target_dir.join("Contents");
        let display_label = sanitize_workflow_name(label);
        let desired_info = info_plist_xml(&display_label);
        let desired_wflow = document_wflow_xml(&workflow_shell_command(exe));
        let info_path = contents.join("Info.plist");
        let wflow_path = contents.join("document.wflow");

        let up_to_date = std::fs::read_to_string(&info_path).ok().as_deref() == Some(&desired_info)
            && std::fs::read_to_string(&wflow_path).ok().as_deref() == Some(&desired_wflow);
        if up_to_date {
            return Ok(changed);
        }

        std::fs::create_dir_all(&contents)
            .map_err(|e| format!("create {}: {e}", contents.display()))?;
        std::fs::write(&info_path, desired_info)
            .map_err(|e| format!("write Info.plist: {e}"))?;
        std::fs::write(&wflow_path, desired_wflow)
            .map_err(|e| format!("write document.wflow: {e}"))?;
        Ok(true)
    }

    #[cfg(target_os = "macos")]
    pub fn apply_context_menu(on: bool, label: &str) -> Result<(), String> {
        let home = std::env::var("HOME").map_err(|e| format!("HOME: {e}"))?;
        let services_dir = PathBuf::from(home).join("Library/Services");
        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let changed = apply_context_menu_in(&services_dir, on, label, &exe)?;
        if changed {
            // Flush and rebuild macOS's pasteboard/services cache in the background:
            // `pbs -update` alone often keeps stale entries until `-flush` runs first.
            std::thread::spawn(|| {
                let _ = std::process::Command::new("/System/Library/CoreServices/pbs")
                    .arg("-flush")
                    .status();
                let _ = std::process::Command::new("/System/Library/CoreServices/pbs")
                    .arg("-update")
                    .status();
            });
        }
        Ok(())
    }
}

/* ---------- Tests: HKCU test key (Windows), scratch dirs (macOS & Linux) ---------- */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_jump_list_carries_the_recents_then_the_blank_new_window() {
        let items = jump_items(
            &[
                "C:\\work\\repo\\".to_owned(),
                "C:\\Program Files\\My Folder".to_owned(),
            ],
            "New Window",
        );
        assert_eq!(
            items,
            vec![
                JumpListItem::Task(JumpTask {
                    title: "repo".to_owned(),
                    description: "C:\\work\\repo".to_owned(),
                    arguments: "\"C:\\work\\repo\"".to_owned()
                }),
                JumpListItem::Task(JumpTask {
                    title: "My Folder".to_owned(),
                    description: "C:\\Program Files\\My Folder".to_owned(),
                    arguments: "\"C:\\Program Files\\My Folder\"".to_owned()
                }),
                JumpListItem::Separator,
                JumpListItem::Task(JumpTask {
                    title: "New Window".to_owned(),
                    description: String::new(),
                    arguments: "--new-window".to_owned()
                })
            ]
        );
    }

    #[test]
    fn the_jump_list_trims_to_the_budget_and_survives_an_empty_recents() {
        let folders: Vec<String> = (0..12)
            .map(|n| format!("C:\\repo\\folder-{n:02}"))
            .collect();
        let items = jump_items(&folders, "New Window");
        let tasks = items
            .iter()
            .filter(|item| matches!(item, JumpListItem::Task(_)))
            .count();
        assert_eq!(
            tasks,
            JUMP_LIST_FOLDER_MAX + 1,
            "the recents cap, plus the New Window task"
        );
        assert!(matches!(items[0], JumpListItem::Task(_)), "newest first");
        assert!(matches!(
            items.last(),
            Some(JumpListItem::Task(JumpTask { arguments, .. }))
                if arguments == "--new-window"
        ));
        // No recents yet: the first launch still shows New Window, no separator.
        assert_eq!(
            jump_items(&[], "New Window"),
            vec![JumpListItem::Task(JumpTask {
                title: "New Window".to_owned(),
                description: String::new(),
                arguments: "--new-window".to_owned()
            })]
        );
    }

    #[test]
    fn catalogue_marks_the_recommended_extensions() {
        let catalog = assoc_list_defaults();
        let recommended: Vec<&str> = catalog
            .iter()
            .filter(|e| e.recommended)
            .map(|e| e.ext.as_str())
            .collect();
        assert_eq!(
            recommended,
            [
                "blf", "asc", "dbc", "bin", "hex", "dmp", "mdmp", "elf", "axf", "map", "dts",
                "dtsi", "dtb", "ihex", "srec", "s19", "s28", "s37", "mot", "uf2", "svd", "config",
                "kconfig", "defconfig", "itb", "its", "mf4", "mdf", "a2l", "plist",
            ]
        );
        assert!(catalog.iter().any(|e| e.ext == "json" && !e.recommended));
    }

    #[test]
    fn apply_filters_out_unknown_extensions() {
        // The platform-specific halves are not exercised here (they touch the real
        // user configuration); this covers the normalisation the halves rely on.
        let raw = [" .BLF", "nope", "asc", ".hex"];
        let selected: Vec<String> = raw
            .iter()
            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|e| CATALOG.iter().any(|(c, _, _)| c == e))
            .collect();
        assert_eq!(selected, ["blf", "asc", "hex"]);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_registration_writes_and_removes_progid() {
        use winreg::enums::HKEY_CURRENT_USER;
        let base_path = format!("Software\\Classes\\ggs-assoc-test-{}", std::process::id());
        let hkcu = winreg::RegKey::predef(HKEY_CURRENT_USER);
        let (base, _) = hkcu.create_subkey(&base_path).unwrap();
        windows_impl::apply_extension(&base, "blf", true).unwrap();
        assert!(base.open_subkey("GGS.blf.1\\shell\\open\\command").is_ok());
        windows_impl::apply_extension(&base, "blf", false).unwrap();
        assert!(base.open_subkey("GGS.blf.1").is_err());
        hkcu.delete_subkey_all(&base_path).unwrap();
    }

    /// The context-menu verb covers every target Zed's does, with the right placeholder:
    /// `%1` for files, folders and drive roots (exact clicked target), `%V` for folder
    /// backgrounds (which have no `%1`). The title is the verb key's default value and
    /// `Icon` is a value on the verb key; removal takes the whole subtree away again.
    #[cfg(target_os = "windows")]
    #[test]
    fn windows_context_menu_writes_and_removes_the_verbs() {
        use winreg::enums::HKEY_CURRENT_USER;
        let base_path = format!(
            "Software\\Classes\\ggs-assoc-ctxmenu-test-{}",
            std::process::id()
        );
        let hkcu = winreg::RegKey::predef(HKEY_CURRENT_USER);
        let (base, _) = hkcu.create_subkey(&base_path).unwrap();
        windows_impl::apply_context_menu(&base, true, "Open with Git Graph Studio").unwrap();
        let command = |target: &str| {
            base.open_subkey(format!("{target}\\shell\\GitGraphStudio\\command"))
                .unwrap()
                .get_value::<String, _>("")
                .unwrap()
        };
        for target in ["*", "Directory", "Drive"] {
            assert!(
                command(target).ends_with("\" \"%1\""),
                "{target} arrives as %1: {}",
                command(target)
            );
        }
        assert!(
            command("Directory\\Background").ends_with("\" \"%V\""),
            "Directory\\Background arrives as %V: {}",
            command("Directory\\Background")
        );
        let verb = base
            .open_subkey("Directory\\shell\\GitGraphStudio")
            .unwrap();
        assert_eq!(
            verb.get_value::<String, _>("").unwrap(),
            "Open with Git Graph Studio"
        );
        assert!(verb.get_value::<String, _>("Icon").is_ok());
        windows_impl::apply_context_menu(&base, false, "").unwrap();
        for (target, _) in windows_impl::CONTEXT_TARGETS {
            assert!(
                base.open_subkey(format!("{target}\\shell\\GitGraphStudio"))
                    .is_err(),
                "{target} verb removed"
            );
        }
        hkcu.delete_subkey_all(&base_path).unwrap();
    }

    /// On Linux the file-manager context menu has no per-user registration; the command
    /// answers a no-op instead of failing, so the same toggle works on every platform.
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    #[test]
    fn context_menu_reports_the_noop_off_windows() {
        let result = context_menu_apply(true, "Open with Git Graph Studio".into()).unwrap();
        assert_eq!(result.message_key, "contextmenu.applied.unsupported");
    }

    /// On macOS `context_menu_apply` manages a Finder Quick Action `.workflow` under
    /// `~/Library/Services` so right-clicking a folder in Finder offers "Open with Git
    /// Graph Studio". Switching language replaces the previous localized workflow without
    /// leaving duplicates, and turning it off removes only ours while keeping foreign
    /// workflows intact.
    #[test]
    fn macos_finder_quick_action_writes_relabels_and_removes_cleanly() {
        let services = tempfile::tempdir().unwrap();
        // A foreign workflow in ~/Library/Services must never be touched.
        let foreign = services.path().join("Other App.workflow/Contents");
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(foreign.join("Info.plist"), "<plist/>").unwrap();

        let exe = std::path::Path::new("/Applications/Git Graph Studio.app/Contents/MacOS/ggs");
        assert!(macos_impl::apply_context_menu_in(
            services.path(),
            true,
            "Open with Git Graph Studio",
            exe,
        )
        .unwrap());
        // Re-applying with identical inputs is a no-op so boot avoids unnecessary pbs flushes.
        assert!(!macos_impl::apply_context_menu_in(
            services.path(),
            true,
            "Open with Git Graph Studio",
            exe,
        )
        .unwrap());

        let en_dir = services.path().join("Open with Git Graph Studio.workflow");
        let info = plist::Value::from_file(en_dir.join("Contents/Info.plist")).unwrap();
        let info_dict = info.as_dictionary().unwrap();
        assert_eq!(
            info_dict.get("CFBundleIdentifier").and_then(plist::Value::as_string),
            Some(macos_impl::WORKFLOW_BUNDLE_ID)
        );
        let service = info_dict
            .get("NSServices")
            .and_then(plist::Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(plist::Value::as_dictionary)
            .unwrap();
        assert!(
            service.get("NSIconName").is_none(),
            "service workflows must omit NSIconName so macOS exposes them as Finder Services"
        );
        assert_eq!(
            service
                .get("NSMenuItem")
                .and_then(plist::Value::as_dictionary)
                .and_then(|d| d.get("default"))
                .and_then(plist::Value::as_string),
            Some("Open with Git Graph Studio")
        );
        let send_types: Vec<&str> = service
            .get("NSSendFileTypes")
            .and_then(plist::Value::as_array)
            .unwrap()
            .iter()
            .filter_map(plist::Value::as_string)
            .collect();
        assert!(send_types.contains(&"public.folder"));
        assert!(send_types.contains(&"public.item"));

        let wflow = plist::Value::from_file(en_dir.join("Contents/document.wflow")).unwrap();
        let cmd = wflow
            .as_dictionary()
            .and_then(|d| d.get("actions"))
            .and_then(plist::Value::as_array)
            .and_then(|a| a.first())
            .and_then(plist::Value::as_dictionary)
            .and_then(|d| d.get("action"))
            .and_then(plist::Value::as_dictionary)
            .and_then(|d| d.get("ActionParameters"))
            .and_then(plist::Value::as_dictionary)
            .and_then(|d| d.get("COMMAND_STRING"))
            .and_then(plist::Value::as_string)
            .unwrap();
        assert!(cmd.contains("open -a '/Applications/Git Graph Studio.app' \"$item\""));

        // Switching language replaces the English workflow with the Chinese one.
        assert!(macos_impl::apply_context_menu_in(
            services.path(),
            true,
            "使用 Git Graph Studio 打开",
            exe,
        )
        .unwrap());
        assert!(!en_dir.exists(), "old localized workflow removed");
        let zh_dir = services.path().join("使用 Git Graph Studio 打开.workflow");
        assert!(zh_dir.join("Contents/Info.plist").is_file());
        assert!(foreign.join("Info.plist").is_file(), "foreign workflow kept");

        // Turning it off removes ours and leaves the foreign workflow untouched.
        assert!(macos_impl::apply_context_menu_in(
            services.path(),
            false,
            "使用 Git Graph Studio 打开",
            exe,
        )
        .unwrap());
        assert!(!zh_dir.exists(), "managed workflow removed");
        assert!(foreign.join("Info.plist").is_file(), "foreign workflow kept");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_registration_writes_all_three_files() {
        let data = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        linux_impl::apply(&["blf".into(), "asc".into()], data.path(), config.path()).unwrap();
        let desktop =
            std::fs::read_to_string(data.path().join("applications/ggs.desktop")).unwrap();
        assert!(desktop.contains("application/x-ggs-blf;application/x-ggs-asc"));
        let xml = std::fs::read_to_string(data.path().join("mime/packages/ggs.xml")).unwrap();
        assert!(xml.contains("<glob pattern=\"*.blf\"/>"));
        let list = std::fs::read_to_string(config.path().join("mimeapps.list")).unwrap();
        assert!(list.contains("application/x-ggs-blf=ggs.desktop"));
        // Unchecking removes the defaults again.
        linux_impl::apply(&[], data.path(), config.path()).unwrap();
        let list = std::fs::read_to_string(config.path().join("mimeapps.list")).unwrap();
        assert!(!list.contains("application/x-ggs-"));
    }

    /// `mimeapps.list` is shared with every other application: rewriting the defaults
    /// must keep foreign default entries and unrelated sections exactly as they were.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_registration_preserves_foreign_mimeapps_entries() {
        let data = tempfile::tempdir().unwrap();
        let config = tempfile::tempdir().unwrap();
        let list = config.path().join("mimeapps.list");
        std::fs::write(
			&list,
			"[Default Applications]\ntext/plain=other.desktop\n[Added Associations]\napplication/pdf=other.desktop\n",
		)
		.unwrap();
        linux_impl::apply(&["blf".into()], data.path(), config.path()).unwrap();
        let rewritten = std::fs::read_to_string(&list).unwrap();
        assert!(
            rewritten.contains("text/plain=other.desktop"),
            "foreign default kept: {rewritten}"
        );
        assert!(rewritten.contains("application/x-ggs-blf=ggs.desktop"));
        assert!(rewritten.contains("[Added Associations]"));
        assert!(
            rewritten.contains("application/pdf=other.desktop"),
            "foreign section untouched: {rewritten}"
        );
        // Unchecking withdraws only GGS's own defaults.
        linux_impl::apply(&[], data.path(), config.path()).unwrap();
        let rewritten = std::fs::read_to_string(&list).unwrap();
        assert!(!rewritten.contains("application/x-ggs-"));
        assert!(rewritten.contains("text/plain=other.desktop"));
        assert!(rewritten.contains("application/pdf=other.desktop"));
    }

    /// On macOS the registration is the bundle's own declaration, decided at build time
    /// (tauri.conf.json); at runtime `assoc_apply` only reports that no-op.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_registration_reports_the_bundle_noop() {
        let result = assoc_apply(vec!["blf".into()]).unwrap();
        assert_eq!(result.message_key, "assoc.applied.macos");
        assert_eq!(result.detail, "");
    }

    #[test]
    fn path_appends_are_idempotent_and_case_insensitive() {
        assert_eq!(append_path_entry("", "C:\\Tools"), "C:\\Tools");
        assert_eq!(append_path_entry("C:\\A", "C:\\Tools"), "C:\\A;C:\\Tools");
        // No duplicate on an exact repeat or a case-only difference, and no trailing
        // separator tricks grow the value.
        assert_eq!(
            append_path_entry("C:\\A;C:\\Tools", "C:\\Tools"),
            "C:\\A;C:\\Tools"
        );
        assert_eq!(
            append_path_entry("C:\\A;c:\\tools", "C:\\TOOLS"),
            "C:\\A;c:\\tools"
        );
        assert_eq!(append_path_entry("C:\\A", ""), "C:\\A");
    }

    /// The registry round-trip of the boot PATH apply, against the real HKCU (the module's
    /// own style): a marker directory is appended idempotently and the original value is
    /// restored afterwards, so the developer's environment is left exactly as it was.
    #[cfg(target_os = "windows")]
    #[test]
    fn user_path_apply_appends_and_restores() {
        use winreg::enums::{RegType, HKEY_CURRENT_USER, KEY_ALL_ACCESS};
        use winreg::{RegKey, RegValue};

        let environment = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags("Environment", KEY_ALL_ACCESS)
            .unwrap();
        let original: Option<(String, RegType)> = environment
            .enum_values()
            .filter_map(Result::ok)
            .find(|(name, _)| name == "Path")
            .map(|(_, value)| {
                let units: Vec<u16> = value
                    .bytes
                    .chunks(2)
                    .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                    .collect();
                let text = String::from_utf16_lossy(&units);
                (text.trim_end_matches('\u{0}').to_owned(), value.vtype)
            });
        let marker = format!(
            "C:\\ggs-path-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );

        // Append through the same core the boot pass uses.
        let current: String = environment.get_value("Path").unwrap_or_default();
        let updated = append_path_entry(&current, &marker);
        let bytes: Vec<u8> = updated
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        environment
            .set_raw_value(
                "Path",
                &RegValue {
                    bytes,
                    vtype: RegType::REG_EXPAND_SZ,
                },
            )
            .unwrap();
        let after: String = environment.get_value("Path").unwrap();
        assert!(after.split(';').any(|entry| entry == marker));
        // Idempotent: the same append is a no-op.
        assert_eq!(append_path_entry(&after, &marker), after);

        // Restore exactly what was there (value and type), or delete what we created.
        match original {
            Some((text, vtype)) => {
                let bytes: Vec<u8> = text
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .flat_map(u16::to_le_bytes)
                    .collect();
                environment
                    .set_raw_value("Path", &RegValue { bytes, vtype })
                    .unwrap();
            }
            None => {
                environment.delete_value("Path").unwrap();
            }
        }
    }

    /// The macOS bundle's `Info.plist` fragment replaces the `CFBundleDocumentTypes` array
    /// the bundler generates from `tauri.conf.json`'s `bundle.fileAssociations` (its keys
    /// merge last, and a dictionary insert replaces), so it carries both the Folder
    /// declaration — `public.folder`, which is what puts "Open With → Git Graph Studio"
    /// on a Finder folder's right-click menu — and the file entry, replicated
    /// field-for-field. This test is the guard: the moment the two declarations drift
    /// apart (an extension added to the config but not the plist, the folder entry lost),
    /// the build fails instead of the Mac install quietly losing its registration.
    #[test]
    fn the_macos_bundle_plist_carries_the_folder_entry_and_mirrors_the_config() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let plist = plist::Value::from_file(manifest.join("Info.plist")).unwrap();
        let types = plist
            .as_dictionary()
            .and_then(|dict| dict.get("CFBundleDocumentTypes"))
            .and_then(plist::Value::as_array)
            .expect("the Info.plist declares CFBundleDocumentTypes");
        assert_eq!(
            types.len(),
            2,
            "exactly the folder entry and the file entry"
        );

        let strings = |entry: &plist::Value, key: &str| -> Vec<String> {
            entry
                .as_dictionary()
                .and_then(|dict| dict.get(key))
                .and_then(plist::Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .filter_map(plist::Value::as_string)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        fn scalar<'a>(entry: &'a plist::Value, key: &str) -> Option<&'a str> {
            entry
                .as_dictionary()
                .and_then(|dict| dict.get(key))
                .and_then(plist::Value::as_string)
        }

        // The folder entry: an Alternate Viewer of `public.folder` — an additional viewer,
        // never a claim on the default (Finder keeps opening folders itself).
        let folder = types
            .iter()
            .find(|entry| {
                strings(entry, "LSItemContentTypes").contains(&"public.folder".to_owned())
            })
            .expect("a public.folder document type");
        assert_eq!(scalar(folder, "CFBundleTypeRole"), Some("Viewer"));
        assert_eq!(scalar(folder, "LSHandlerRank"), Some("Alternate"));

        // The file entry mirrors `bundle.fileAssociations`: the same extensions, name,
        // role and rank the bundler would have generated from the config.
        let config: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(manifest.join("tauri.conf.json")).unwrap(),
        )
        .unwrap();
        let associations = config["bundle"]["fileAssociations"]
            .as_array()
            .expect("tauri.conf.json declares fileAssociations");
        assert_eq!(
            associations.len(),
            1,
            "a second association must be mirrored into Info.plist and this test grown with it"
        );
        let mut expected: Vec<String> = associations[0]["ext"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|value| value.as_str().map(str::to_owned))
            .collect();
        expected.sort();
        let file = types
            .iter()
            .find(|entry| !strings(entry, "CFBundleTypeExtensions").is_empty())
            .expect("an extension-based document type");
        let mut declared = strings(file, "CFBundleTypeExtensions");
        declared.sort();
        assert_eq!(declared, expected);
        assert_eq!(
            scalar(file, "CFBundleTypeName"),
            associations[0]["name"].as_str()
        );
        assert_eq!(scalar(file, "CFBundleTypeRole"), Some("Editor"));
        assert_eq!(scalar(file, "LSHandlerRank"), Some("Default"));
    }
}
