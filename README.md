<div align="center">

<img src="brand/slices/looker_icon.png" width="112" height="112" alt="Looker logo">

# Looker

**A fast file explorer and file viewer for Windows 11**

<a href="https://apps.microsoft.com/detail/9NV130N4C2GZ?mode=direct"><picture><source media="(prefers-color-scheme: dark)" srcset="https://get.microsoft.com/images/en-us%20light.svg"><img src="https://get.microsoft.com/images/en-us%20dark.svg" width="180" alt="Get it from Microsoft"></picture></a>

[![Latest release](https://img.shields.io/github/v/release/fayewave/Looker?label=release&color=2E47F5)](https://github.com/fayewave/Looker/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/fayewave/Looker/total?label=downloads&color=2ea44f)](https://github.com/fayewave/Looker/releases)
[![Platform](https://img.shields.io/badge/platform-Windows%2011%20(x64)-0078D4)](#-download)
[![License](https://img.shields.io/badge/license-GPL--3.0-A42E2B?logo=gnu&logoColor=white)](LICENSE)

[Features](#-features) · [Comparison](#-comparison-with-file-explorer) · [Download](#-download) · [Shortcuts](#-keyboard-shortcuts) · [Build](#-build-from-source)

</div>

<picture><source media="(prefers-color-scheme: dark)" srcset="brand/screenshots/readme/looker-dark.webp"><img src="brand/screenshots/readme/looker-light.webp" alt="Looker's file explorer with a folder of photos, and the selected photo shown large beside the list"></picture>

<br>

Looker is a file explorer and a file viewer in one free app. Browse your folders in tabs and side-by-side panes, then double-click a photo, video or PDF to open it in its own window. It's written in Rust and draws its own interface with Direct2D.

## ⚡ Comparison with File Explorer

| | Looker | File Explorer |
| --- | --- | --- |
| Opening a folder of 100,000 files | 0.12 s | 0.54 s |
| Search | File names on every drive you index, as you type | Quick only in the folders Windows has indexed |
| Folders side by side | Up to twelve panes in one window | One folder at a time in each window |
| Folder sizes | In the Size column | In each folder's Properties |
| Batch rename | Find and replace, numbers and dates, with a preview | One name with a number after it |
| Opening photos, video and documents | In Looker | In other apps |

Times are medians of six rounds on the same PC, from opening the folder until its files are on screen, with the folder already in Windows' cache.

## ✨ Features

<table>
<tr>
<td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset="brand/screenshots/readme/search-dark.webp"><img src="brand/screenshots/readme/search-light.webp" width="390" alt="A search for coast lists eight matching files and folders, with the folder each one is in"></picture><br><b>Search</b>: find files by name on every drive you index, with results as you type. Filters such as <code>camera:x100</code>, <code>rating:4+</code> or <code>taken:2024</code> narrow a folder down.</td>
<td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset="brand/screenshots/readme/panes-dark.webp"><img src="brand/screenshots/readme/panes-light.webp" width="390" alt="Two folders side by side in one window, one as a list and one as thumbnails"></picture><br><b>Panes</b>: drag a tab to any edge to split the window. You can have up to twelve panes, each with its own tabs and Inspector.</td>
</tr>
<tr>
<td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset="brand/screenshots/readme/inspector-dark.webp"><img src="brand/screenshots/readme/inspector-light.webp" width="390" alt="A photo selected in the file list is shown beside it in the Inspector"></picture><br><b>Inspector</b>: press <kbd>Space</kbd> to look at a photo, video or document beside or under the list. Double-click it to open it in a window of its own.</td>
<td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset="brand/screenshots/readme/rename-dark.webp"><img src="brand/screenshots/readme/rename-light.webp" width="390" alt="The Batch rename window replaces IMG_ with Holiday and lists each new name before renaming"></picture><br><b>Batch rename</b>: find and replace, number files or put the date first, and check every new name before you rename. You can save the presets you use often.</td>
</tr>
<tr>
<td width="50%" valign="top"><img src="brand/screenshots/readme/edit.webp" width="390" alt="A photo in the editor, with crop, rotate, straighten and exposure controls"><br><b>Photo editor</b>: press <kbd>E</kbd> to crop or straighten a photo and adjust its exposure and colour. Edited HDR photos keep their brightness, and you can paste the same edits onto other photos.</td>
<td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset="brand/screenshots/readme/video-dark.webp"><img src="brand/screenshots/readme/video-light.webp" width="390" alt="A 4K video playing with a subtitle and the playback controls"></picture><br><b>Video and audio</b>: play 4K and HDR video with subtitles, jump between chapters and step through a frame at a time. Audio shows its cover art beside a waveform or spectrogram.</td>
</tr>
<tr>
<td colspan="2" valign="top"><img src="brand/screenshots/readme/file-types.webp" width="806" alt="Icons of 42 file types Looker opens, from JPG, CR3 and PSD to MP4, FLAC, PDF, DOCX, ZIP and STL"><br><b>336 file types</b>: photos, camera RAW, video, audio, documents, archives and 3D models all open in Looker (<a href="#-formats">full list</a>).</td>
</tr>
</table>

<table>
<tr>
<td width="50%" valign="top"><b>Folder sizes</b><br>See how big each folder is in the Size column, and click a size to calculate it again.</td>
<td width="50%" valign="top"><b>Tags and favourites</b><br>Mark files with colour tags and stars, and find them all again in the sidebar.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Photo details</b><br>The info panel shows a photo's camera settings and histogram, and lets you edit its title, keywords and rating.</td>
<td width="50%" valign="top"><b>Convert and compress</b><br>Convert photos to JPG, PNG, WebP, AVIF and other formats, and make ZIP or 7z archives.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Documents</b><br>Read PDF, Word, Excel and PowerPoint files, look inside archives, and turn 3D models around.</td>
<td width="50%" valign="top"><b>Text and code</b><br>Edit text and Markdown with spell check and find and replace. Code is coloured in more than 20 languages, and JSON, XML, YAML, TOML and CSV files are checked for mistakes as you type.</td>
</tr>
<tr>
<td width="50%" valign="top"><b>Phones and cameras</b><br>Open phones, cameras, cloud folders and the Recycle Bin from the sidebar, and use the items other apps add to the right-click menu.</td>
<td width="50%" valign="top"><b>Themes and keys</b><br>Pick from 14 themes, change the text size and row spacing, and set your own key for almost every command.</td>
</tr>
</table>

## 📦 Download

Get Looker from the [Microsoft Store](https://apps.microsoft.com/detail/9NV130N4C2GZ?mode=direct), or open `Looker.appinstaller` from the [latest release](https://github.com/fayewave/Looker/releases/latest). Both kinds of install update themselves when a new version comes out. You need Windows 11 on an x64 PC.

To use Looker in place of File Explorer, turn on **Open folders in Looker** in Settings > Explorer. Folders, drives and <kbd>Win</kbd>+<kbd>E</kbd> then open in Looker until you turn it off.

## 📄 Formats

<details>
<summary>All 336 file types</summary>

- **Images:** JPEG, PNG, APNG, GIF, WebP, BMP, TIFF, HEIC, AVIF, JPEG XL, JPEG XR, JPEG 2000, SVG, ICO, PSD, XCF,
  TGA, DDS, VTF, PCX, Netpbm, QOI, OpenEXR, Radiance HDR
- **Camera RAW:** Canon, Nikon, Sony, Fujifilm, Panasonic, Olympus, Pentax, Samsung, Leica, Hasselblad, Phase One,
  Minolta, Kodak, Epson, Mamiya, DNG
- **Video:** MP4, MOV, MKV, WebM, AVI, WMV, MPEG-TS and M2TS, MPEG and VOB, MXF, 3GP, FLV, Ogg, RealMedia, DV,
  raw H.264/HEVC/VVC streams and dozens of game formats; every common codec, ProRes and DNxHR included
- **Audio:** MP3, AAC, M4A, FLAC, WAV, AIFF, Ogg, Opus, WMA, ALAC, WavPack, Monkey's Audio, Dolby, DTS, DSD, MIDI,
  tracker modules and game audio
- **Subtitles:** SRT, ASS/SSA, WebVTT, PGS, VobSub, DVB, teletext, closed captions and more
- **Archives:** ZIP, 7z, RAR, TAR, gzip, bzip2, xz, Zstandard, CAB, ISO, comic books
- **Documents:** PDF, Word (.docx), Excel (.xlsx), PowerPoint (.pptx), text, Markdown, JSON, XML, YAML, TOML, INI, CSV and source code
- **3D:** OBJ, STL, PLY, 3MF, glTF

</details>

## 🔑 Keyboard shortcuts

You can change most of these in Settings > Keybinds.

**File explorer**

| Action | Keys |
| --- | --- |
| Search files and commands | <kbd>Alt</kbd>+<kbd>Space</kbd> |
| Open the Inspector | <kbd>Space</kbd> |
| New tab / close tab | <kbd>Ctrl</kbd>+<kbd>T</kbd> / <kbd>Ctrl</kbd>+<kbd>W</kbd> |
| Split the window | <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+arrow key |
| Search the folder | <kbd>Ctrl</kbd>+<kbd>F</kbd> |
| Rename / delete | <kbd>F2</kbd> / <kbd>Delete</kbd> |
| Undo | <kbd>Ctrl</kbd>+<kbd>Z</kbd> |
| Settings | <kbd>Ctrl</kbd>+<kbd>,</kbd> |

**Viewer**

| Action | Keys |
| --- | --- |
| Previous / next file | <kbd>←</kbd> / <kbd>→</kbd> |
| Zoom | Mouse wheel |
| Fit to window / 100 % | <kbd>Ctrl</kbd>+<kbd>0</kbd> / <kbd>Ctrl</kbd>+<kbd>1</kbd> |
| Full screen / slideshow | <kbd>F11</kbd> / <kbd>F5</kbd> |
| Play or pause | <kbd>Space</kbd> |
| Info panel / thumbnails | <kbd>Ctrl</kbd>+<kbd>I</kbd> / <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>T</kbd> |
| Edit / rotate | <kbd>E</kbd> / <kbd>Ctrl</kbd>+<kbd>R</kbd> |

## 🔧 Build from source

You need Windows 11, [Rust](https://rustup.rs) with the MSVC toolchain, Visual Studio's C++ build tools, the Windows
SDK, PowerShell 7 and Git. Turn on Developer Mode in Windows to install your own build.

```powershell
pwsh scripts/Build-Codecs.ps1       # once: HEIC, AVIF, camera RAW, video, subtitles and archives (30 to 60 minutes)
cd native
cargo build --profile fast
cargo test --profile fast
cd ..
pwsh scripts/Publish-Native.ps1     # builds Looker again for release and installs it
```

`Publish-Native.ps1` uses the same app identity as the Microsoft Store version, so your build replaces the Looker you
have installed. Looker also runs without the codecs, but then it can't play video or open archives, and it relies on
Windows' own extensions for HEIC, AVIF and camera RAW.

The code is in `native/src`.

## 💬 Feedback

Report a bug or suggest a feature in [Issues](https://github.com/fayewave/Looker/issues).

## 🙏 Acknowledgements

Looker is built on these open source projects, among others:

| Project | Used for |
| --- | --- |
| [windows-rs](https://github.com/microsoft/windows-rs) | Rust bindings for Windows |
| [FFmpeg](https://ffmpeg.org/) | Video and audio |
| [libass](https://github.com/libass/libass) | Subtitles |
| [libheif](https://github.com/strukturag/libheif), [libavif](https://github.com/AOMediaCodec/libavif), [dav1d](https://code.videolan.org/videolan/dav1d), [jxl-oxide](https://github.com/tirr-c/jxl-oxide) | HEIC, AVIF and JPEG XL photos |
| [LibRaw](https://www.libraw.org/) | Camera RAW photos |
| [libarchive](https://www.libarchive.org/) | Archives |
| [Lucide](https://lucide.dev/), [Tabler Icons](https://tabler.io/icons), [Inter](https://rsms.me/inter/) | Icons and typeface |

Settings > About lists the rest.

## ⚖️ Licence

Looker's code is under the [GNU General Public License, version 3](LICENSE). The Looker and VEIL names and logos aren't
covered by it, so give a modified version its own name and icon if you share it. The fonts, icons and libraries Looker
uses keep their own licences, which you can read in Settings > About.

<div align="center">
<br>
<sub>Looker · File explorer and viewer for Windows · © 2026 fayewave</sub>
</div>
