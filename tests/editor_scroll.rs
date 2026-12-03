use std::{
    env, fs,
    path::PathBuf,
    process::{Child, Command},
    ptr,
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
}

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

#[test]
fn scrolling_after_appending_lines_keeps_the_final_paragraph_selectable() {
    let filename = format!("scroll-end-{}.txt", std::process::id());
    let directory = env::temp_dir().join(filename.replace(".txt", ""));
    fs::create_dir(&directory).unwrap();
    let path = directory.join(&filename);
    fs::write(&path, "original line\r\n".repeat(100)).unwrap();
    let _viewer = Viewer {
        child: Command::new(
            env::var_os("SKETIO_VIEWER_TEST_EXE")
                .unwrap_or_else(|| env!("CARGO_BIN_EXE_SketioViewer").into()),
        )
        .arg("--new-window")
        .arg(path)
        .env("LOCALAPPDATA", &directory)
        .spawn()
        .unwrap(),
        directory,
    };
    let title: Vec<u16> = format!("{filename} — Sketio Viewer\0")
        .encode_utf16()
        .collect();
    let mut editor: HWND = ptr::null_mut();
    wait_for("the document window did not finish loading", || {
        let window = unsafe { FindWindowW(ptr::null(), title.as_ptr()) };
        editor = unsafe { GetDlgItem(window, 111) };
        !editor.is_null()
            && unsafe { IsWindowVisible(editor) } != 0
            && send(editor, EM_GETLINECOUNT, 0, 0) >= 100
    });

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
