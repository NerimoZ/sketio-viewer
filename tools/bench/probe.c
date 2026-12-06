#ifndef UNICODE
#define UNICODE
#endif
#ifndef _UNICODE
#define _UNICODE
#endif
#define WIN32_LEAN_AND_MEAN
#include <windows.h>

#include <psapi.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>
static LARGE_INTEGER freq;
static double now(void) {
  LARGE_INTEGER t;
  QueryPerformanceCounter(&t);
  return 1e3 * (double)t.QuadPart / (double)freq.QuadPart;
}
typedef struct {
  DWORD pid;
  HWND w, e;
} state;
static BOOL CALLBACK top(HWND h, LPARAM p) {
  state *s = (state *)p;
  DWORD pid = 0;
  WCHAR n[128];
  GetWindowThreadProcessId(h, &pid);
  if (pid == s->pid && IsWindowVisible(h) && GetClassNameW(h, n, 128) &&
      !wcscmp(n, L"SketioDocumentsViewer")) {
    s->w = h;
    return FALSE;
  }
  return TRUE;
}
static BOOL CALLBACK child(HWND h, LPARAM p) {
  state *s = (state *)p;
  WCHAR n[128];
  if (IsWindowVisible(h) && GetClassNameW(h, n, 128) &&
      (!_wcsicmp(n, L"RichEdit50W") || !_wcsicmp(n, L"RICHEDIT60W"))) {
    s->e = h;
    return FALSE;
  }
  return TRUE;
}
static BOOL msg(HWND h, UINT m, WPARAM w, LPARAM l, DWORD timeout,
                DWORD_PTR *out) {
  return (BOOL)SendMessageTimeoutW(h, m, w, l, SMTO_ABORTIFHUNG | SMTO_BLOCK,
                                   timeout, out);
}
static char *slurp(const wchar_t *f, size_t *n) {
  FILE *x = _wfopen(f, L"rb");
  if (!x)
    return NULL;
  if (fseek(x, 0, SEEK_END)) {
    fclose(x);
    return NULL;
  }
  const long len = ftell(x);
  if (len < 0 || fseek(x, 0, SEEK_SET)) {
    fclose(x);
    return NULL;
  }
  *n = (size_t)len;
  char *b = malloc(*n + 1);
  if (!b || fread(b, 1, *n, x) != *n) {
    free(b);
    fclose(x);
    return NULL;
  }
  b[*n] = 0;
  fclose(x);
  return b;
}
static int eq_newlines(const wchar_t *a, const wchar_t *b) {
  while (*a && *b) {
    wchar_t x = *a++, y = *b++;
    if (x == L'\r') {
      if (*a == L'\n')
        a++;
      x = L'\n';
    }
    if (y == L'\r') {
      if (*b == L'\n')
        b++;
      y = L'\n';
    }
    if (x != y)
      return 0;
  }
  return !*a && !*b;
}
// For an inactive resumed draft, first prove that the *other* active
// document loaded in full. Close only that known clean tab to switch.
static int exact_small(HWND control, const wchar_t *expected) {
  wchar_t text[16384] = {0};
  DWORD_PTR ret = 0;
  return wcslen(expected) < sizeof(text) / sizeof(*text) - 1 &&
         msg(control, WM_GETTEXT, sizeof(text) / sizeof(*text), (LPARAM)text,
             8000, &ret) &&
         eq_newlines(expected, text);
}
int wmain(int argc, wchar_t **v) {
  const int batch = argc >= 8 && !wcscmp(v[6], L"--batch");
  if (argc < 5 || (!batch && argc > 8) || argc > 40 ||
      (argc > 5 && _wtoi(v[3]) != 1)) {
    fprintf(
        stderr,
        "probe.exe app.exe fixture.txt repetitions label "
        "[profile [expected.txt|--seed-draft|--batch [additional files...]]]\n");
    return 1;
  }
  const int session = argc > 5;
  const int seed = argc == 7 && !wcscmp(v[6], L"--seed-draft");
  const int activate = !batch && argc == 8;
  const wchar_t *expected = (argc >= 7 && !seed && !batch) ? v[6] : v[2];
  wchar_t *active_text = NULL;
  if (activate) {
    size_t an = 0;
    char *bytes = slurp(v[7], &an);
    if (!bytes || an == 0 || an >= 8192)
      return 2;
    active_text = calloc(an + 1, sizeof(*active_text));
    if (!active_text ||
        !MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, bytes, (int)an,
                             active_text, (int)an))
      return 3;
    free(bytes);
  }
  QueryPerformanceFrequency(&freq);
  size_t n = 0;
  char *raw = slurp(expected, &n);
  if (!raw || n < 3) {
    fprintf(stderr, "bad fixture\n");
    return 2;
  }
  int len =
      MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, raw, (int)n, NULL, 0);
  if (!len)
    return 3;
  wchar_t *original = calloc(len + 1, sizeof(*original)),
          *buf = calloc(len <= 32000 ? 2 * len + 3 : 1, sizeof(*buf));
  if (!original || !buf)
    return 3;
  MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, raw, (int)n, original,
                      len);
  int min = len;
  for (int i = 0; i + 1 < len; i++)
    if (original[i] == 13 && original[i + 1] == 10)
      min--;
  wchar_t temp[MAX_PATH], input[MAX_PATH], name_buf[MAX_PATH],
      statepath[MAX_PATH];
  const wchar_t *name = v[2];
  if (session) {
    if (!SetEnvironmentVariableW(L"LOCALAPPDATA", v[5]))
      return 4;
  } else {
    if (!GetTempPathW(MAX_PATH, temp) ||
        !GetTempFileNameW(temp, L"skb", 0, input))
      return 4;
    DeleteFileW(input);
    const wchar_t *ext = wcsrchr(v[2], L'.');
    if (!ext || wcslen(ext) > 10)
      return 2;
    if (_snwprintf(name_buf, MAX_PATH, L"%ls%ls", input, ext) < 0 ||
        _snwprintf(statepath, MAX_PATH, L"%ls.state", input) < 0 ||
        !CreateDirectoryW(statepath, NULL) ||
        !SetEnvironmentVariableW(L"LOCALAPPDATA", statepath))
      return 4;
    name = name_buf;
  }
  int failed = 0;
  for (int run = 0; run < _wtoi(v[3]); run++) {
    int ok = 0;
    DWORD_PTR ret = 0;
    if (!session) {
      FILE *o = _wfopen(name, L"wb");
      if (!o)
        return 4;
      const size_t wrote = fwrite(raw, 1, n, o);
      if (fclose(o) || wrote != n)
        return 4;
    }
    wchar_t command[32768];
    int written =
        session && !seed && !batch
            ? _snwprintf(command, 32768, L"\"%ls\"", v[1])
            : _snwprintf(command, 32768, L"\"%ls\" --new-window \"%ls\"", v[1],
                         name);
    if (written < 0 || written >= 32767)
      return 4;
    if (batch)
      for (int extra = 7; extra < argc; ++extra) {
        if (wcschr(v[extra], L'"'))
          return 4;
        const int room = 32768 - written;
        const int added = _snwprintf(command + written, room, L" \"%ls\"", v[extra]);
        if (added < 0 || added >= room)
          return 4;
        written += added;
      }
    STARTUPINFOW si = {0};
    si.cb = sizeof(si);
    PROCESS_INFORMATION pi = {0};
    double t = now(), window = -1, ready = -1, save = -1;
    double activate_start = -1, switch_ms = -1;
    size_t ws = 0, peak = 0;
    if (!CreateProcessW(v[1], command, NULL, NULL, FALSE, 0, NULL, NULL, &si,
                        &pi)) {
      fprintf(stderr, "CreateProcess fail %lu\n", GetLastError());
      return 5;
    }
    state s = {.pid = pi.dwProcessId};
    while (now() - t < 180000 &&
           WaitForSingleObject(pi.hProcess, 0) == WAIT_TIMEOUT) {
      if (!s.w) {
        EnumWindows(top, (LPARAM)&s);
        if (s.w)
          window = now() - t;
      }
      if (s.w && !s.e)
        EnumChildWindows(s.w, child, (LPARAM)&s);
      if (activate && activate_start < 0) {
        if (s.e && exact_small(s.e, active_text)) {
          ready = now() - t;
          activate_start = now();
          if (!msg(s.w, WM_COMMAND, 120, 0, 180000, &ret))
            break;
          s.e = NULL;
        }
        Sleep(2);
        continue;
      }
      if (s.e && msg(s.e, WM_GETTEXTLENGTH, 0, 0, 180000, &ret) &&
          ret >= (DWORD)min) {
        double candidate = now() - t;
        int count = (int)ret;
        if (count > 2 * len + 1) {
          fprintf(stderr, "bad length %d %d\n", count, len);
          break;
        }
        if (len <= 32000) {
          if (!msg(s.e, WM_GETTEXT, (WPARAM)(2 * len + 2), (LPARAM)buf, 180000,
                   &ret)) {
            fprintf(stderr, "WM_GETTEXT failed\n");
            break;
          }
          if (!eq_newlines(original, buf))
            continue;
        } else {
          // WM_GETTEXT is not a supported bulk RichEdit retrieval interface
          // above 64K. Instead query a complete editable EOF selection using
          // marshalled, system-range EM_SETSEL/EM_GETSEL, then prove actual end
          // content and full bytes on save.
          DWORD begin = 0, end = 0;
          if (!msg(s.e, EM_SETSEL, (WPARAM)(min - 1), (LPARAM)min, 180000,
                   &ret) ||
              !msg(s.e, EM_GETSEL, (WPARAM)&begin, (LPARAM)&end, 180000, &ret))
            break;
          if (begin != (DWORD)(min - 1) || end != (DWORD)min) {
            Sleep(2);
            continue;
          }
        }
        if (activate)
          switch_ms = candidate + t - activate_start;
        else
          ready = candidate;
        ok = 1;
        break;
      }
      Sleep(2);
    }
    if (ok) {
      PROCESS_MEMORY_COUNTERS_EX pm = {0};
      pm.cb = sizeof(pm);
      GetProcessMemoryInfo(pi.hProcess, (PROCESS_MEMORY_COUNTERS *)&pm,
                           sizeof(pm));
      ws = pm.WorkingSetSize;
      peak = pm.PeakPagefileUsage;
      if (seed) {
        ok = msg(s.e, EM_SETSEL, 2, 3, 20000, &ret) &&
             msg(s.e, EM_REPLACESEL, TRUE, (LPARAM)L"D", 30000, &ret);
      } else {
        double e = now();
        // Replace first ASCII char without changing file length, then prove the
        // entire tail survives.
        if (!msg(s.e, EM_SETSEL, 0, 1, 20000, &ret) ||
            !msg(s.e, EM_REPLACESEL, TRUE, (LPARAM)L"Z", 30000, &ret) ||
            !msg(s.w, WM_COMMAND, 133, 0, 180000, &ret)) {
          ok = 0;
        }
        size_t checkn = 0;
        char *c = slurp(name, &checkn);
        if (!c || checkn != n || c[0] != 'Z' || memcmp(c + 1, raw + 1, n - 1)) {
          fprintf(stderr, "saved bytes differ\n");
          ok = 0;
        }
        free(c);
        save = now() - e;
        if (ok) {
          if (!msg(s.e, EM_SETSEL, (WPARAM)(min - 1), (LPARAM)min, 20000,
                   &ret) ||
              !msg(s.e, EM_REPLACESEL, TRUE, (LPARAM)L"Y", 30000, &ret) ||
              !msg(s.w, WM_COMMAND, 133, 0, 180000, &ret)) {
            ok = 0;
          }
          c = slurp(name, &checkn);
          if (!c || checkn != n || c[0] != 'Z' || c[n - 1] != 'Y' ||
              memcmp(c + 1, raw + 1, n - 2)) {
            fprintf(stderr, "EOF edit or saved bytes differ\n");
            ok = 0;
          }
          free(c);
        }
      }
    }
    if (s.w && ok)
      PostMessageW(s.w, WM_CLOSE, 0, 0);
    const DWORD wait =
        ok ? WaitForSingleObject(pi.hProcess, seed ? 60000 : 3000)
           : WAIT_TIMEOUT;
    if (wait != WAIT_OBJECT_0) {
      TerminateProcess(pi.hProcess, 1);
      WaitForSingleObject(pi.hProcess, 3000);
      if (seed)
        ok = 0;
    }
    if (seed && ok) {
      size_t untouched = 0;
      char *bytes = slurp(name, &untouched);
      ok = bytes && untouched == n && !memcmp(bytes, raw, n);
      free(bytes);
    }
    printf("run,%ls,%zu,%d,%.3f,%.3f,%.3f,%zu,%zu,%d", v[4], n, run, window,
           ready, save, ws, peak, ok);
    if (session)
      printf(",%.3f", switch_ms);
    putchar('\n');
    fflush(stdout);
    CloseHandle(pi.hThread);
    CloseHandle(pi.hProcess);
    if (!ok) {
      failed = 1;
      break;
    }
  }
  if (!session)
    DeleteFileW(name);
  free(active_text);
  free(buf);
  free(original);
  free(raw);
  return failed ? 6 : 0;
}
