use neutrino_host::config;
use neutrino_host::setup::{self, Claim};
use neutrino_proto::login::MIN_PASSWORD;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

const FILES: &[(&str, &[u8])] = &include!(concat!(env!("OUT_DIR"), "/files.rs"));

const WELCOME: usize = 100;
const WELCOME_TEXT: i32 = 101;
const PASSWORD: usize = 200;
const PASSWORD_FIELD: i32 = 201;
const PROGRESS: usize = 300;
const PROGRESS_BAR: i32 = 301;
const DONE: usize = 400;
const DONE_TEXT: i32 = 401;

const TITLE: PCWSTR = w!("Neutrino Setup");
const WM_INSTALLED: u32 = WM_APP;

static UPDATE: OnceLock<bool> = OnceLock::new();
static PAGES: OnceLock<usize> = OnceLock::new();
/// Until everything is installed: from then on it may be uninstalled.
static CLAIM: Mutex<Option<Claim>> = Mutex::new(None);
static CHOSEN: Mutex<Option<String>> = Mutex::new(None);
static OUTCOME: Mutex<Option<Result<(), String>>> = Mutex::new(None);

pub fn run() {
    let Some(claim) = Claim::take() else {
        // The other one may be a wizard: show that.
        match unsafe { FindWindowW(None, TITLE) } {
            Ok(w) => drop(unsafe { SetForegroundWindow(w) }),
            Err(_) => setup::say("Neutrino is being uninstalled. Try again once that's done.", MB_ICONWARNING),
        }
        return;
    };
    *CLAIM.lock().unwrap() = Some(claim);
    if let Some(why) = setup::unsupported() {
        return setup::say(why, MB_ICONWARNING);
    }
    let _ = UPDATE.set(setup::present());
    let has_password = matches!(config::load_account(), Ok(Some(_)))
        || (setup::present() && config::load_or_create().is_ok_and(|c| !c.password));
    let title = if update() { w!("Update Neutrino") } else { w!("Install Neutrino") };
    let mut pages = vec![page(WELCOME, title, Some(welcome))];
    if !has_password {
        pages.push(page(PASSWORD, w!("Choose a password"), Some(password)));
    }
    pages.push(page(PROGRESS, if update() { w!("Updating") } else { w!("Installing") }, Some(progress)));
    pages.push(page(DONE, w!("Neutrino is ready"), Some(done)));
    let _ = PAGES.set(pages.len());
    unsafe {
        let mut wizard = PROPSHEETHEADERW_V2 {
            dwSize: size_of::<PROPSHEETHEADERW_V2>() as u32,
            dwFlags: PSH_WIZARD | PSH_AEROWIZARD | PSH_PROPSHEETPAGE | PSH_USEICONID,
            hInstance: module(),
            pszCaption: TITLE,
            nPages: pages.len() as u32,
            ..Default::default()
        };
        wizard.Anonymous1.pszIcon = PCWSTR(1 as *const u16);
        wizard.Anonymous3.ppsp = pages.as_mut_ptr();
        PropertySheetW(&mut wizard);
    }
}

fn update() -> bool {
    UPDATE.get().copied().unwrap_or(false)
}

fn module() -> windows::Win32::Foundation::HINSTANCE {
    unsafe { GetModuleHandleW(None) }.map(|m| m.into()).unwrap_or_default()
}

fn page(template: usize, title: PCWSTR, run: DLGPROC) -> PROPSHEETPAGEW {
    let mut p = PROPSHEETPAGEW {
        dwSize: size_of::<PROPSHEETPAGEW>() as u32,
        dwFlags: PSP_USEHEADERTITLE,
        hInstance: module(),
        pfnDlgProc: run,
        pszHeaderTitle: title,
        ..Default::default()
    };
    p.Anonymous1.pszTemplate = PCWSTR(template as *const u16);
    p
}

/// Messages to the wizard around a page. Posted: it's still changing pages
/// while it tells them about it.
fn tell(page: HWND, msg: u32, wp: usize, lp: isize) {
    unsafe {
        if let Ok(wizard) = GetParent(page) {
            let _ = PostMessageW(Some(wizard), msg, WPARAM(wp), LPARAM(lp));
        }
    }
}

/// The index of the last page.
fn last_page() -> usize {
    PAGES.get().map_or(0, |n| n - 1)
}

fn buttons(page: HWND, on: u32) {
    tell(page, PSM_SETWIZBUTTONS, 0, on as isize);
}

fn name_next(page: HWND, name: PCWSTR) {
    tell(page, PSM_SETNEXTTEXTW, 0, name.0 as isize);
}

/// What a page's WM_NOTIFY is about.
fn notice(msg: u32, lp: LPARAM) -> Option<u32> {
    (msg == WM_NOTIFY).then(|| unsafe { (*(lp.0 as *const NMHDR)).code })
}

/// Answers a notification with something other than yes.
fn answer(page: HWND, value: isize) -> isize {
    // DWLP_MSGRESULT
    unsafe { SetWindowLongPtrW(page, WINDOW_LONG_PTR_INDEX(0), value) };
    1
}

fn set_text(page: HWND, id: i32, text: &str) {
    unsafe {
        let _ = SetDlgItemTextW(page, id, &HSTRING::from(text));
    }
}

unsafe extern "system" fn welcome(page: HWND, msg: u32, _: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        let text = if update() {
            "This updates the Neutrino on this PC and keeps its settings. Anyone connected to it is disconnected."
        } else {
            "Neutrino lets you use this PC from your Mac or Android device. It starts with Windows and can be \
             uninstalled like any other app."
        };
        set_text(page, WELCOME_TEXT, text);
        return 1;
    }
    if notice(msg, lp) == Some(PSN_SETACTIVE) {
        // The password is the page between, if it's asked.
        let installs_next = last_page() == 2;
        name_next(page, if !installs_next { w!("&Next") } else if update() { w!("&Update") } else { w!("&Install") });
        buttons(page, PSWIZB_NEXT);
    }
    0
}

unsafe extern "system" fn password(page: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    let typed = || {
        let mut text = [0u16; 130];
        let n = unsafe { GetDlgItemTextW(page, PASSWORD_FIELD, &mut text) } as usize;
        String::from_utf16_lossy(&text[..n])
    };
    let check = || {
        let long_enough = typed().chars().count() >= MIN_PASSWORD;
        buttons(page, if long_enough { PSWIZB_BACK | PSWIZB_NEXT } else { PSWIZB_BACK });
    };
    unsafe {
        match msg {
            WM_INITDIALOG => {
                SendDlgItemMessageW(page, PASSWORD_FIELD, EM_LIMITTEXT, WPARAM(128), LPARAM(0));
                return 1;
            }
            WM_COMMAND if (wp.0 >> 16) as u32 == EN_CHANGE => check(),
            _ => {}
        }
        match notice(msg, lp) {
            Some(PSN_SETACTIVE) => {
                // This enables the button too, so first.
                name_next(page, w!("&Install"));
                check();
                if let Ok(f) = GetDlgItem(Some(page), PASSWORD_FIELD) {
                    let _ = SetFocus(Some(f));
                }
            }
            Some(PSN_WIZNEXT) => *CHOSEN.lock().unwrap() = Some(typed()),
            _ => {}
        }
    }
    0
}

unsafe extern "system" fn progress(page: HWND, msg: u32, _: WPARAM, lp: LPARAM) -> isize {
    unsafe {
        match notice(msg, lp) {
            Some(PSN_SETACTIVE) => {
                buttons(page, 0);
                tell(page, PSM_ENABLEWIZBUTTONS, 0, PSWIZB_CANCEL as isize);
                SendDlgItemMessageW(page, PROGRESS_BAR, PBM_SETMARQUEE, WPARAM(1), LPARAM(0));
                let to = page.0 as isize;
                std::thread::spawn(move || {
                    *OUTCOME.lock().unwrap() = Some(install());
                    *CLAIM.lock().unwrap() = None;
                    let _ = PostMessageW(Some(HWND(to as _)), WM_INSTALLED, WPARAM(0), LPARAM(0));
                });
            }
            // Too late.
            Some(PSN_QUERYCANCEL) => return answer(page, 1),
            _ => {}
        }
    }
    if msg == WM_INSTALLED {
        tell(page, PSM_SETWIZBUTTONS, 0, PSWIZB_NEXT as isize);
        tell(page, PSM_PRESSBUTTON, PSBTN_NEXT as usize, 0);
    }
    0
}

unsafe extern "system" fn done(page: HWND, msg: u32, _: WPARAM, lp: LPARAM) -> isize {
    if notice(msg, lp) != Some(PSN_SETACTIVE) {
        return 0;
    }
    if let Some(Err(why)) = OUTCOME.lock().unwrap().as_ref() {
        set_text(page, DONE_TEXT, why);
        let title = w!("Neutrino couldn't be installed");
        tell(page, PSM_SETHEADERTITLEW, last_page(), title.0 as isize);
    } else {
        set_text(
            page,
            DONE_TEXT,
            "Neutrino's icon is by the clock, maybe behind the ^ arrow. Right-click it for this PC's IP address \
             and the settings.\n\nTo connect, open Neutrino on your Mac or Android device.",
        );
    }
    buttons(page, PSWIZB_FINISH);
    tell(page, PSM_SHOWWIZBUTTONS, 0, (PSWIZB_BACK | PSWIZB_CANCEL) as isize);
    0
}

fn install() -> Result<(), String> {
    let chosen = CHOSEN.lock().unwrap().take();
    let files: Vec<(PathBuf, &[u8])> = FILES.iter().map(|(name, data)| (PathBuf::from(name), *data)).collect();
    setup::install(&files, chosen.as_deref()).map_err(|e| e.to_string())
}
