<p align="center">
  <img src="docs/readme/hero-dotted-clean.png" alt="Sketio! Viewer — Markdown and plain text for Windows" width="100%">
</p>

<p align="center">
  <a href="https://github.com/NerimoZ/sketio-viewer/releases/download/v0.1.5/Sketio-Viewer-Setup-0.1.5-x64.exe"><img src="docs/readme/download-installer-v0.1.5.png" alt="Download the Sketio Viewer 0.1.5 installer for Windows x64" width="48%"></a>
  <a href="https://github.com/NerimoZ/sketio-viewer/releases/download/v0.1.5/SketioViewer.exe"><img src="docs/readme/download-portable-v0.1.5.png" alt="Download the standalone Sketio Viewer 0.1.5 executable for Windows x64" width="48%"></a>
</p>

![Time from launch until TXT or Markdown is ready in the editor for Sketio Viewer 0.1.4 and 0.1.5.](docs/readme/startup-v0.1.5.png)

![Private working set and peak committed memory when opening TXT in Sketio Viewer 0.1.4 and 0.1.5.](docs/readme/memory-v0.1.5.png)

![Executable size for two versions of Sketio Viewer, Windows Notepad, and NeNe Nib.](docs/readme/disk-v0.1.5.png)

![Elapsed time and peak committed memory when changing one character and saving TXT in both Viewer versions.](docs/readme/save-v0.1.5.png)

<details>
<summary>Benchmark data and method</summary>

Sketio Viewer v0.1.4 and v0.1.5 were tested on the same Windows 11 PC (build 26200, Intel Core i3‑10100F). Both versions opened the same local UTF-8 files in fresh processes with isolated profiles. The filesystem cache was warm. Results are medians after one warm-up, with alternating version order and nine runs per TXT size or seven per Markdown size.

The runs used a private, noninteractive Windows desktop. Time starts at process launch and ends when the native RichEdit control exposes the loaded text. The check confirms the first line. Memory is sampled 300 ms later. The older comparison with Windows Notepad and NeNe Nib measured pixels on the visible desktop. [Earlier benchmark and methodology](https://github.com/NerimoZ/sketio-viewer/tree/v0.1.4) · [Raw samples for 0.1.5](docs/readme/benchmark-v0.1.5.json)

#### Time until TXT is ready

| File | Sketio v0.1.4 | Sketio v0.1.5 |
| --- | ---: | ---: |
| 4 KiB TXT | 90 ms | 94 ms |
| 4 MiB TXT | 322 ms | 334 ms |
| 16 MiB TXT | 1,040 ms | 1,075 ms |

#### Time until Markdown is ready

| File | Sketio v0.1.4 | Sketio v0.1.5 |
| --- | ---: | ---: |
| 64 KiB Markdown | 187 ms | 202 ms |
| 256 KiB Markdown | 306 ms | 301 ms |

#### Private working set opening TXT

| File | Sketio v0.1.4 | Sketio v0.1.5 |
| --- | ---: | ---: |
| 4 KiB TXT | 2.06 MiB | 2.05 MiB |
| 4 MiB TXT | 14.51 MiB | 14.78 MiB |
| 16 MiB TXT | 50.76 MiB | 51.16 MiB |

#### Peak committed memory opening TXT

| File | Sketio v0.1.4 | Sketio v0.1.5 |
| --- | ---: | ---: |
| 4 KiB TXT | 2.69 MiB | 2.68 MiB |
| 4 MiB TXT | 15.19 MiB | 15.45 MiB |
| 16 MiB TXT | 51.55 MiB | 53.03 MiB |

#### Edit and save time

The editor replaced one character with an equal-length character and saved the file. The saved bytes were verified after every run. The 16 MiB save test was repeated after the first pass varied with disk load. Its result uses the median of all 18 samples for each version, including both passes.

| File | Sketio v0.1.4 | Sketio v0.1.5 |
| --- | ---: | ---: |
| 4 KiB TXT | 13 ms | 16 ms |
| 4 MiB TXT | 114 ms | 84 ms |
| 16 MiB TXT | 533 ms | 311 ms |

#### Peak committed memory after editing and saving

| File | Sketio v0.1.4 | Sketio v0.1.5 |
| --- | ---: | ---: |
| 4 KiB TXT | 2.74 MiB | 2.85 MiB |
| 4 MiB TXT | 53.39 MiB | 37.39 MiB |
| 16 MiB TXT | 197.18 MiB | 132.12 MiB |

#### Executable size

| Main executable | Bytes | Size |
| --- | ---: | ---: |
| Sketio Viewer v0.1.4 | 1,078,272 | 1.03 MiB |
| Sketio Viewer v0.1.5 | 1,016,832 | 0.97 MiB |
| Windows Notepad 11.2609.11.0 | 3,212,128 | 3.06 MiB |
| [NeNe Nib 1.1.0](https://github.com/hideyukiMORI/nene-nib/releases/tag/v1.1.0) | 4,571,648 | 4.36 MiB |

</details>

<details>
<summary>Installation, shortcuts, and build instructions</summary>

## Install

Run the Windows x64 installer for the current user or open the standalone EXE. Choose **Sketio Viewer** in **Settings → Apps → Default apps** to make it the default for `.md`, `.markdown`, and `.txt`.

## Use

Launch the viewer or pass a Markdown or TXT file on the command line.

```powershell
& .\target\release\SketioViewer.exe .\README.md
```

| Shortcut | Action |
| --- | --- |
| Ctrl+N | New text tab |
| Ctrl+Shift+N | New window |
| Ctrl+O | Open Markdown or TXT |
| Ctrl+S | Save changes |
| Ctrl+Shift+S | Save as |
| Ctrl+Alt+S | Save all modified tabs |
| Ctrl+P | Print |
| Ctrl+R | Reload the current file |
| Ctrl+G | Go to line |
| F5 | Insert local time and date |
| Ctrl+F | Find in the current document |
| Ctrl+H | Find and replace |
| F3 / Shift+F3 | Next / previous match |
| Alt+Left | Return to the previous document |
| Ctrl+Shift+L | Switch light and dark |

The viewer restores your tabs at launch and reads background documents when you first select them.

Drop a Markdown or TXT file into the window to open it. TXT files always display as plain text. In Markdown files, the line with the caret shows the original markup while headings, wrapping tables, nested lists, task checkboxes, quotes, and inline styles stay formatted on surrounding lines. Use the **Markdown on/off** button in the status bar or **View → Markdown formatting** to switch between live formatting and plain source.

Use **View → Reading view** for embedded images and clickable links. Relative assets and documents work offline. Web links open in your default browser.

## Build

Build the native viewer on Windows x64 with the Rust MSVC toolchain.

```powershell
cargo test --locked --bin SketioViewer
cargo build --release --locked --bin SketioViewer
```

Build the Windows installer with Inno Setup 6 installed.

```powershell
pwsh -File .\installer\build.ps1
```

</details>
