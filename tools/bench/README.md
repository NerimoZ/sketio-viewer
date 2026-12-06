# Windows open and save benchmark

Use two release executables built with the **same** Rust toolchain, target and flags. In a Windows x64 terminal with MinGW-w64 GCC (or a VS x64 Native Tools prompt with `cl.exe`), run:

```powershell
pwsh -File tools/bench/run-native.ps1 -Baseline C:\builds\baseline\SketioViewer.exe -Candidate C:\builds\candidate\SketioViewer.exe -Runs 7 -OutDir C:\temp\sketio-bench-new
```

The output directory must be new or empty. The script generates disposable UTF-8 TXT (4 KiB, 4 MiB and 16 MiB), a 64 KiB Markdown document, and a Cyrillic/emoji fixture. Add `-Extended` to also verify the candidate's 64 MiB TXT path. Do not enable that option for candidates without verified 64 MiB support. The harness never edits a supplied document. The destination and temporary benchmark state may be deleted after the run.

* Fresh process, isolated app settings, warm filesystem, same fixture and executable type for both revisions. Warm up both applications; alternate order on each measured pass. A run that cannot read, edit and save the complete file fails.
* `window_ms`: process creation to first visible top-level Sketio window.
* `full_ready_ms`: process creation to the first responsive visible RichEdit exposing the expected length. Small files are also read back using WM_GETTEXT. Large files require selecting the exact expected EOF offset; all runs must subsequently survive editing at the first and last characters and verify the entire saved file byte-for-byte. The large-file probe does not depend on WM_GETTEXT beyond its documented 64K limit, and it never touches the clipboard. This is **not** a screenshot-based first-paint metric. It intentionally does not count an empty window or a prefix as a fast load.
* `edit_save_ms`: replace the first ASCII character, save through the application's normal command, then check **all** bytes, including line endings. An additional untimed edit/save at EOF checks the last character and the untouched middle. These tests do not exercise every Markdown layout, UI interaction, or Windows file-sharing configuration.
* `samples.csv` includes unfiltered warmup rows (pass 0), measured samples, working set and peak commit at verification; `summary.json` excludes warmups and includes medians, OS, CPU, binary size and hash. These memory figures are not the same as private working set at +300 ms in the published v0.1.5 results. Results on one runner aren't directly comparable with numbers from another computer.

For changed renderer/virtual-editor designs, use a second real user-facing full-document and edit-readiness probe rather than replacing full-text availability with first-window or viewport readiness.
