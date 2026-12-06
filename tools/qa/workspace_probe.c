#ifndef UNICODE
#define UNICODE
#endif
#ifndef _UNICODE
#define _UNICODE
#endif
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdio.h>
#include <string.h>
#include <wchar.h>

enum { CMD_FIND = 102, ID_QUERY = 106, ID_FIND_PANEL = 112, CMD_NEW_TAB = 126, CMD_SAVE = 133 };
struct app {
    PROCESS_INFORMATION process;
    HWND window;
    HWND editor;
};

static BOOL CALLBACK find_window(HWND window, LPARAM data) {
    struct app *app = (struct app *)data;
    DWORD pid;
    GetWindowThreadProcessId(window, &pid);
    WCHAR name[64];
    if (pid == app->process.dwProcessId && IsWindowVisible(window) &&
        GetClassNameW(window, name, 64) &&
        !wcscmp(name, L"SketioDocumentsViewer")) {
        app->window = window;
        return FALSE;
    }
    return TRUE;
}

static BOOL CALLBACK find_editor(HWND window, LPARAM data) {
    struct app *app = (struct app *)data;
    WCHAR name[64];
    if (IsWindowVisible(window) && GetClassNameW(window, name, 64) &&
        !_wcsicmp(name, L"RICHEDIT50W")) {
        app->editor = window;
        return FALSE;
    }
    return TRUE;
}

static BOOL message(HWND window, UINT msg, WPARAM w, LPARAM l) {
    DWORD_PTR result = 0;
    return !!SendMessageTimeoutW(window, msg, w, l,
                                SMTO_ABORTIFHUNG | SMTO_BLOCK, 8000, &result);
}

static BOOL start(struct app *app, const wchar_t *exe, const wchar_t *path) {
    STARTUPINFOW startup = {0};
    startup.cb = sizeof(startup);
    WCHAR command[32768];
    const int written = path ?
        swprintf(command, 32768, L"\"%ls\" --new-window \"%ls\"", exe, path) :
        swprintf(command, 32768, L"\"%ls\"", exe);
    memset(app, 0, sizeof(*app));
    if (written < 0 ||
        !CreateProcessW(exe, command, NULL, NULL, FALSE, 0, NULL, NULL, &startup, &app->process)) {
        return FALSE;
    }
    const ULONGLONG deadline = GetTickCount64() + 20000;
    while (GetTickCount64() < deadline &&
           WaitForSingleObject(app->process.hProcess, 0) == WAIT_TIMEOUT) {
        EnumWindows(find_window, (LPARAM)app);
        if (app->window) {
            EnumChildWindows(app->window, find_editor, (LPARAM)app);
            if (app->editor)
                return TRUE;
        }
        Sleep(25);
    }
    return FALSE;
}

static BOOL has_text(struct app *app, const wchar_t *expected) {
    WCHAR content[1024] = {0};
    app->editor = NULL;
    EnumChildWindows(app->window, find_editor, (LPARAM)app);
    return app->editor && message(app->editor, WM_GETTEXT, 1024, (LPARAM)content)
        && !wcscmp(content, expected);
}

static HWND query_box(struct app *app) {
    HWND panel = GetDlgItem(app->window, ID_FIND_PANEL);
    return panel ? GetDlgItem(panel, ID_QUERY) : NULL;
}

static BOOL find_selection(struct app *app, const wchar_t *query, DWORD start, DWORD end) {
    HWND box = query_box(app);
    if (!box || !message(box, WM_SETTEXT, 0, (LPARAM)query))
        return FALSE;
    const ULONGLONG deadline = GetTickCount64() + 3000;
    while (GetTickCount64() < deadline) {
        DWORD a = (DWORD)-1, b = (DWORD)-1;
        if (message(app->editor, EM_GETSEL, (WPARAM)&a, (LPARAM)&b) && a == start && b == end)
            return TRUE;
        Sleep(25);
    }
    return FALSE;
}

static BOOL replace(struct app *app, int start, int end, const wchar_t *text) {
    return app->editor && message(app->editor, EM_SETSEL, (WPARAM)start, end)
        && message(app->editor, EM_REPLACESEL, TRUE, (LPARAM)text);
}

static BOOL stop(struct app *app, BOOL crash) {
    if (!app->process.hProcess)
        return FALSE;
    if (crash)
        TerminateProcess(app->process.hProcess, 49);
    else if (app->window)
        PostMessageW(app->window, WM_CLOSE, 0, 0);
    const BOOL stopped = WaitForSingleObject(app->process.hProcess, 12000) == WAIT_OBJECT_0;
    if (!stopped)
        TerminateProcess(app->process.hProcess, 50);
    CloseHandle(app->process.hThread);
    CloseHandle(app->process.hProcess);
    memset(app, 0, sizeof(*app));
    return stopped;
}

static BOOL write_ascii(const wchar_t *path, const char *text) {
    FILE *file = _wfopen(path, L"wb");
    if (!file)
        return FALSE;
    const size_t size = strlen(text);
    const BOOL ok = fwrite(text, 1, size, file) == size;
    return fclose(file) == 0 && ok;
}

static BOOL disk_equals(const wchar_t *path, const char *expected) {
    FILE *file = _wfopen(path, L"rb");
    if (!file)
        return FALSE;
    char actual[1024];
    const size_t n = fread(actual, 1, sizeof(actual), file);
    const BOOL ok = !ferror(file) && n == strlen(expected) && !memcmp(actual, expected, n);
    fclose(file);
    return ok;
}

static BOOL wait_snapshot(const wchar_t *profile) {
    WCHAR pattern[MAX_PATH];
    if (swprintf(pattern, MAX_PATH,
                 L"%ls\\Sketio Documents Viewer\\drafts\\*.draft", profile) < 0)
        return FALSE;
    const ULONGLONG deadline = GetTickCount64() + 12000;
    while (GetTickCount64() < deadline) {
        WIN32_FIND_DATAW data;
        HANDLE find = FindFirstFileW(pattern, &data);
        if (find != INVALID_HANDLE_VALUE) {
            FindClose(find);
            return TRUE;
        }
        Sleep(75);
    }
    return FALSE;
}

#define REQUIRE(test, details) do { \
    if (!(test)) { fprintf(stderr, "Workspace regression: %s\n", details); goto failed; } \
} while (0)

int wmain(int argc, wchar_t **argv) {
    if (argc != 3) {
        fprintf(stderr, "workspace-probe.exe candidate.exe test-directory\n");
        return 2;
    }
    struct app app = {0};
    WCHAR named_profile[MAX_PATH], crash_profile[MAX_PATH];
    WCHAR named[MAX_PATH], extensionless[MAX_PATH], suffixed[MAX_PATH];
    if (swprintf(named_profile, MAX_PATH, L"%ls\\named-state", argv[2]) < 0 ||
        swprintf(crash_profile, MAX_PATH, L"%ls\\crash-state", argv[2]) < 0 ||
        swprintf(named, MAX_PATH, L"%ls\\sample.log", argv[2]) < 0 ||
        swprintf(extensionless, MAX_PATH, L"%ls\\notes", argv[2]) < 0 ||
        swprintf(suffixed, MAX_PATH, L"%ls\\notes.txt", argv[2]) < 0)
        return 2;
    REQUIRE(CreateDirectoryW(named_profile, NULL) && CreateDirectoryW(crash_profile, NULL),
            "test directories must be new");
    REQUIRE(SetEnvironmentVariableW(L"LOCALAPPDATA", named_profile), "isolated temporary profile");

    REQUIRE(write_ascii(named, "old log"), "write named synthetic input");
    REQUIRE(start(&app, argv[1], named) && has_text(&app, L"old log"), "open .log from command line");
    REQUIRE(replace(&app, 0, 3, L"draft") && has_text(&app, L"draft log"), "edit opened document");
    REQUIRE(stop(&app, FALSE), "close edited window without a save prompt");
    REQUIRE(disk_equals(named, "old log"), "normal exit must not write the original");
    REQUIRE(write_ascii(named, "external change"), "simulate external edit while closed");
    REQUIRE(start(&app, argv[1], NULL) && has_text(&app, L"draft log"), "restore edited log instead of external contents");
    REQUIRE(stop(&app, FALSE) && disk_equals(named, "external change"),
            "closing a restored draft must not overwrite an external change");
    puts("PASS: named draft survives exit; outside edit and original are untouched.");

    REQUIRE(write_ascii(extensionless, "one line"), "create extensionless file");
    REQUIRE(start(&app, argv[1], extensionless) && has_text(&app, L"one line"), "open extensionless file");
    REQUIRE(message(app.window, WM_COMMAND, CMD_FIND, 0) &&
            find_selection(&app, L"one", 0, 3) && find_selection(&app, L"line", 4, 8),
            "find selects different ranges in unchanged text");
    REQUIRE(replace(&app, 0, 3, L"new") &&
            find_selection(&app, L"new", 0, 3),
            "find discards the old text snapshot after editing");
    REQUIRE(message(app.window, WM_COMMAND, CMD_SAVE, 0), "save extensionless file");
    REQUIRE(disk_equals(extensionless, "new line") &&
            GetFileAttributesW(suffixed) == INVALID_FILE_ATTRIBUTES, "save keeps the exact filename");
    REQUIRE(stop(&app, FALSE), "close clean named document");
    puts("PASS: editing and saving an extensionless file keeps its exact path.");

    REQUIRE(SetEnvironmentVariableW(L"LOCALAPPDATA", crash_profile), "isolated crash profile");
    REQUIRE(start(&app, argv[1], NULL), "start with an empty workspace");
    REQUIRE(message(app.window, WM_COMMAND, CMD_NEW_TAB, 0) && has_text(&app, L""), "open an untitled tab");
    REQUIRE(replace(&app, 0, 0, L"unsaved text") && has_text(&app, L"unsaved text"), "write untitled draft");
    REQUIRE(wait_snapshot(crash_profile), "idle checkpoint published without saving or exiting");
    REQUIRE(stop(&app, TRUE), "simulate a crash after the checkpoint");
    REQUIRE(start(&app, argv[1], NULL) && has_text(&app, L"unsaved text"), "restore an untitled document after crash");
    REQUIRE(stop(&app, FALSE), "close recovered untitled window without a prompt");
    puts("PASS: background recovery checkpoint restores an untitled tab after process termination.");
    return 0;
failed:
    if (app.process.hProcess)
        stop(&app, TRUE);
    return 1;
}
