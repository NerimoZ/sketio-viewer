use std::{
    env, fs,
    path::PathBuf,
    process::{Child, Command},
    ptr,
    sync::Mutex,
    thread::sleep,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::ClientToScreen,
    UI::{
        Controls::{EM_GETFIRSTVISIBLELINE, EM_GETLINECOUNT, EM_GETSEL, EM_LINEINDEX, EM_SETSEL},
        WindowsAndMessaging::*,
    },
};

struct Viewer {
    child: Child,
    directory: PathBuf,
    document: PathBuf,
}

static DESKTOP: Mutex<()> = Mutex::new(());

impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn wait_for(description: &str, mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !predicate() {
        assert!(Instant::now() < deadline, "{description}");
        sleep(Duration::from_millis(20));
    }
}

fn point(x: i32, y: i32) -> isize {
    (x as u16 as isize) | ((y as u16 as isize) << 16)
}

fn send(window: HWND, message: u32, word: usize, long: isize) -> isize {
    unsafe { SendMessageW(window, message, word, long) }
}

fn open_viewer(name: &str, extension: &str, contents: &str) -> (Viewer, HWND, HWND) {
    let stem = format!("{name}-{}", std::process::id());
    let filename = format!("{stem}.{extension}");
    let directory = env::temp_dir().join(stem);
    fs::create_dir(&directory).unwrap();
    let path = directory.join(&filename);
    fs::write(&path, contents).unwrap();
    let viewer = Viewer {
        child: Command::new(
            env::var_os("SKETIO_VIEWER_TEST_EXE")
                .unwrap_or_else(|| env!("CARGO_BIN_EXE_SketioViewer").into()),
        )
        .arg("--new-window")
        .arg(&path)
        .env("LOCALAPPDATA", &directory)
        .spawn()
        .unwrap(),
        directory,
        document: path,
    };
    let title: Vec<u16> = format!("{filename} — Sketio Viewer\0")
        .encode_utf16()
        .collect();
    let mut editor: HWND = ptr::null_mut();
    let mut window: HWND = ptr::null_mut();
    wait_for("the document window did not finish loading", || {
        window = unsafe { FindWindowW(ptr::null(), title.as_ptr()) };
        editor = unsafe { GetDlgItem(window, 111) };
        !editor.is_null()
            && unsafe { IsWindowVisible(editor) } != 0
            && send(editor, WM_GETTEXTLENGTH, 0, 0) > 0
    });
    (viewer, window, editor)
}

#[test]
fn unicode_controls_survive_edit_search_undo_and_save() {
    let _desktop = DESKTOP.lock().unwrap_or_else(|error| error.into_inner());
    let content = "# Title\r\nA\u{2028}B\u{2029}C\u{b}D\u{c}E\u{7}\u{fffd}\u{fffc}\u{fff9}\u{fdd0}\u{10000}😀\r\n";
    for extension in ["txt", "md"] {
        let (viewer, window, editor) = open_viewer("unicode-edit", extension, content);
        let command = |id| send(window, WM_COMMAND, id, 0);
        send(editor, EM_SETSEL, 0, 0);
        send(editor, WM_CHAR, b'X' as usize, 1);
        command(133);
        assert_eq!(
            fs::read_to_string(&viewer.document).unwrap(),
            format!("X{content}")
        );
        command(136);
        command(133);
        assert_eq!(fs::read_to_string(&viewer.document).unwrap(), content);
        command(137);
        command(153); // Find and replace.
        let panel = unsafe { GetDlgItem(window, 112) };
        let set_text = |id, value: &str| {
            let units: Vec<_> = value.encode_utf16().chain([0]).collect();
            send(
                unsafe { GetDlgItem(panel, id) },
                WM_SETTEXT,
                0,
                units.as_ptr() as isize,
            );
        };
        set_text(106, "\u{2029}");
        let at = format!("X{content}")
            .split('\u{2029}')
            .next()
            .unwrap()
            .replace("\r\n", "\n")
            .encode_utf16()
            .count() as isize;
        wait_for("the Unicode paragraph separator was not selected", || {
            send(editor, EM_GETSEL, 0, 0) == at | ((at + 1) << 16)
        });
        set_text(110, "\u{2028}\u{fff9}");
        command(148); // Replace all.
        command(133);
        assert_eq!(
            fs::read_to_string(&viewer.document).unwrap(),
            format!("X{content}").replace('\u{2029}', "\u{2028}\u{fff9}")
        );
    }
}

#[test]
fn scrolling_after_appending_lines_keeps_the_final_paragraph_selectable() {
    let _desktop = DESKTOP.lock().unwrap_or_else(|error| error.into_inner());
    let (_viewer, _, editor) = open_viewer("scroll-end", "txt", &"original line\r\n".repeat(100));
    let mut center = POINT { x: 100, y: 100 };
    assert_ne!(unsafe { ClientToScreen(editor, &mut center) }, 0);
    let wheel_to_end = || {
        let delta = (-12000_i16 as u16 as usize) << 16;
        assert_ne!(
            unsafe { PostMessageW(editor, WM_MOUSEWHEEL, delta, point(center.x, center.y)) },
            0
        );
    };
    wait_for(
        "the mouse wheel did not reach the original last page",
        || {
            if send(editor, EM_GETFIRSTVISIBLELINE, 0, 0) > 60 {
                return true;
            }
            wheel_to_end();
            sleep(Duration::from_millis(180));
            false
        },
    );
    let original_top = send(editor, EM_GETFIRSTVISIBLELINE, 0, 0);
    let rows = send(editor, EM_GETLINECOUNT, 0, 0);
    let eof = send(editor, EM_LINEINDEX, (rows - 1) as usize, 0);
    assert!(eof > 0);
    send(editor, EM_SETSEL, eof as usize, eof);
    for _ in 0..45 {
        unsafe {
            assert_ne!(PostMessageW(editor, WM_KEYDOWN, 13, 0x001c0001), 0);
            assert_ne!(
                PostMessageW(editor, WM_KEYUP, 13, 0xc01c0001u32 as isize),
                0
            );
        }
    }
    wait_for("Enter did not append the empty paragraphs", || {
        send(editor, EM_GETLINECOUNT, 0, 0) == rows + 45
    });
    let marker = "selectable";
    for ch in marker.bytes() {
        send(editor, WM_CHAR, ch.into(), 1);
    }
    let last = (send(editor, EM_GETSEL, 0, 0) as u32 & 0xffff) as i32;
    assert_eq!(last as isize, eof + 45 + marker.len() as isize);
    wheel_to_end();
    wait_for(
        "scroll remained clamped to the old last page after Enter",
        || send(editor, EM_GETFIRSTVISIBLELINE, 0, 0) > original_top + 25,
    );

    let mut rect: RECT = unsafe { std::mem::zeroed() };
    assert_ne!(unsafe { GetClientRect(editor, &mut rect) }, 0);
    // Locate the word by native mouse hit-testing. This works even on a desktop
    // where another window owns the system caret while the test is running.
    let first = last - marker.len() as i32;
    let mut inside_word = 0;
    wait_for("the final line has no scrollable space below it", || {
        wheel_to_end();
        sleep(Duration::from_millis(220));
        let x = 25 * unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(editor) } as i32 / 96;
        let (mut top, mut bottom) = (4, rect.bottom * 3 / 4);
        while top <= bottom {
            let y = (top + bottom) / 2;
            inside_word = point(x, y);
            send(editor, WM_LBUTTONDOWN, 1, inside_word);
            send(editor, WM_LBUTTONUP, 0, inside_word);
            let hit = send(editor, EM_GETSEL, 0, 0) as u16 as i32;
            if hit <= first {
                top = y + 1;
            } else if hit >= last {
                bottom = y - 1;
            } else {
                return true;
            }
        }
        false
    });
    send(editor, WM_LBUTTONDBLCLK, 1, inside_word);
    send(editor, WM_LBUTTONUP, 0, inside_word);
    let selection = send(editor, EM_GETSEL, 0, 0) as u32;
    let selected = (selection as u16 as i32, (selection >> 16) as i32);
    assert_eq!(
        selected,
        (first, last),
        "double click at y={}",
        inside_word >> 16
    );
}

#[test]
fn incremental_search_respects_wrap_and_escape_restores_the_search_field() {
    let _desktop = DESKTOP.lock().unwrap_or_else(|error| error.into_inner());
    let (_viewer, window, editor) =
        open_viewer("search-wrap", "txt", "once at the head, nothing after.");
    let command = |id| send(window, WM_COMMAND, id, 0);
    command(102); // Find
    let panel = unsafe { GetDlgItem(window, 112) };
    let query = unsafe { GetDlgItem(panel, 106) };
    command(151); // Wrap around off
    send(editor, EM_SETSEL, 16, 16);
    let before = send(editor, EM_GETSEL, 0, 0);
    let once: Vec<u16> = "once\0".encode_utf16().collect();
    send(query, WM_SETTEXT, 0, once.as_ptr() as isize);
    // The find panel forwards EN_CHANGE through the main window's queue.
    // Deliver it synchronously before checking the incremental result.
    send(window, WM_COMMAND, 106 | (0x0300 << 16), query as isize);
    assert_eq!(send(editor, EM_GETSEL, 0, 0), before);
    command(108); // Find next
    assert_eq!(send(editor, EM_GETSEL, 0, 0), before);
    command(151);
    command(108);
    assert_eq!(send(editor, EM_GETSEL, 0, 0), 4 << 16);

    let thread = unsafe { GetWindowThreadProcessId(window, ptr::null_mut()) };
    let focused = || {
        let mut state: GUITHREADINFO = unsafe { std::mem::zeroed() };
        state.cbSize = size_of::<GUITHREADINFO>() as u32;
        assert_ne!(unsafe { GetGUIThreadInfo(thread, &mut state) }, 0);
        state.hwndFocus
    };
    wait_for("the search field never received keyboard focus", || {
        focused() == query
    });
    send(window, WM_APP + 1, 0, 0); // File menu
    let menu = unsafe { GetLastActivePopup(window) };
    assert_ne!(menu, window);
    wait_for("the open menu never received keyboard focus", || {
        focused() == menu
    });
    assert_ne!(unsafe { PostMessageW(menu, WM_KEYDOWN, 27, 1) }, 0);
    wait_for(
        "Escape left the menu open",
        || unsafe { IsWindow(menu) } == 0,
    );
    wait_for("Escape did not return focus to the search field", || {
        focused() == query
    });
}

fn editor_text(editor: HWND) -> String {
    let length = send(editor, WM_GETTEXTLENGTH, 0, 0) as usize;
    let mut buffer = vec![0u16; length + 1];
    let used = send(
        editor,
        WM_GETTEXT,
        buffer.len(),
        buffer.as_mut_ptr() as isize,
    );
    String::from_utf16(&buffer[..used as usize])
        .unwrap()
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

fn append_group(editor: HWND, text: &str) {
    send(editor, EM_SETSEL, i32::MAX as usize, i32::MAX as isize);
    for unit in text.encode_utf16() {
        send(editor, WM_CHAR, unit as usize, 1);
    }
    send(editor, WM_USER + 88, 0, 0); // EM_STOPGROUPTYPING
}

#[test]
fn undo_and_redo_survive_save_tab_switches_and_markdown_reading() {
    let _desktop = DESKTOP.lock().unwrap_or_else(|error| error.into_inner());
    for (extension, source) in [
        ("txt", "A plain line\nbody"),
        ("md", "# Heading\n\n**bold** and [link](note.md)\n\nbody"),
    ] {
        let (viewer, window, _) = open_viewer("undo-history", extension, source);
        let editor = || unsafe { GetDlgItem(window, 111) };
        let command = |id| send(window, WM_COMMAND, id, 0);
        let first = format!("{source}X");
        let second = format!("{first}Y");
        assert_eq!(editor_text(editor()), source);
        append_group(editor(), "X");
        append_group(editor(), "Y");
        assert_eq!(editor_text(editor()), second);
        command(133); // Save (Ctrl+S)
        assert_eq!(fs::read_to_string(&viewer.document).unwrap(), second);

        command(126); // New tab with its own native history
        assert_eq!(editor_text(editor()), "");
        append_group(editor(), "Z");
        assert_eq!(editor_text(editor()), "Z");
        command(136);
        assert_eq!(editor_text(editor()), "");
        command(120);
        assert_eq!(editor_text(editor()), second);
        command(136);
        assert_eq!(editor_text(editor()), first);

        let visit_reading = |expected: &str| {
            if extension == "md" {
                command(135);
                let reading = editor_text(editor());
                assert!(
                    reading.contains("Heading") && !reading.contains("**bold**"),
                    "{reading:?}"
                );
                command(135);
                assert_eq!(editor_text(editor()), expected);
            }
        };
        visit_reading(&first);
        command(136);
        assert_eq!(editor_text(editor()), source);
        assert_eq!(send(editor(), 0x00c6, 0, 0), 0); // EM_CANUNDO
        assert_ne!(send(editor(), WM_USER + 85, 0, 0), 0); // EM_CANREDO
        command(133);
        assert_eq!(fs::read_to_string(&viewer.document).unwrap(), source);

        command(126);
        assert_eq!(editor_text(editor()), "");
        command(120);
        assert_eq!(editor_text(editor()), source);
        visit_reading(source);
        command(137);
        assert_eq!(editor_text(editor()), first);
        command(137);
        assert_eq!(editor_text(editor()), second);
        command(133);
        assert_eq!(fs::read_to_string(&viewer.document).unwrap(), second);
    }
}
