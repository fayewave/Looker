<p align="left">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="brand/slices/looker_v4_full_white.png">
    <img src="brand/slices/looker_v4_full_black.png" alt="Looker" width="400">
  </picture>
</p>

Looker is a file explorer and a file viewer in one free app for Windows 11. Browse your folders in tabs and
side-by-side panes, then double-click a photo, video or PDF to open it in its own window.

<a href="https://apps.microsoft.com/detail/9NV130N4C2GZ?mode=direct">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://get.microsoft.com/images/en-us%20light.svg">
    <img src="https://get.microsoft.com/images/en-us%20dark.svg" alt="Get it from Microsoft" width="200">
  </picture>
</a>

You can also install it by opening `Looker.appinstaller` from the
[latest release](https://github.com/fayewave/Looker/releases/latest). A copy installed that way updates itself when
a new version comes out.

<img src="brand/screenshots/readme-looker.jpg" alt="Looker's file explorer, with a photo open in its own window on top" width="800">

## File explorer

- Search every drive by name. Looker keeps its own index, so results appear as you type.
- Drag a tab to any edge to split the window. You can have up to twelve panes, each with its own Inspector.
- Press `Space` to look at a photo, video or document in the Inspector, a panel beside or under the list.
- See how big each folder is in the Size column.
- Copy, move, rename and delete with undo, and drag files to and from other apps.
- Rename files in batches, and make ZIP or 7z archives.
- Mark files with colour tags and favourites, find them again in the sidebar, and narrow a folder down with filters such as `camera:x100`,
  `rating:4+` or `taken:2024`.
- Give a folder its own view and sort order, or use the same view for every folder.
- Open the Recycle Bin, phones and cameras, and use the items other apps add to Windows' right-click menu.

To use Looker in place of File Explorer, turn on **Open folders in Looker** in Settings > Explorer. Folders, drives
and Win+E then open in Looker until you turn it off.

<img src="brand/screenshots/readme-panes.jpg" alt="Four folders open in one Looker window" width="800">

## Photos

- A photo shows as soon as you open it, and Looker loads the next ones in the folder while you look at it.
- The info panel shows a photo's camera settings and histogram, and lets you edit its title, keywords and rating.
- Press `E` to crop or straighten a photo and adjust its exposure and colour.
- Convert photos to JPG, PNG, WebP, AVIF and other formats.
- Photos are colour managed, and an HDR display shows HDR photos at their full brightness.

<img src="brand/screenshots/readme-info.jpg" alt="A photo with the info panel open" width="800">

## Video and audio

- Looker plays 4K and HDR video, steps through it a frame at a time, jumps between chapters and shows subtitles
  in nearly any format.
- Audio files show their cover art beside a waveform or spectrogram, and you can loop part of a track.
- iPhone Live Photos and Android motion photos play their video.

<img src="brand/screenshots/readme-video.jpg" alt="A video playing with subtitles" width="800">

## Documents, text and code

- Read PDF, Word, Excel and PowerPoint files, look inside archives, and turn 3D models around.
- Text and Markdown files open in a tabbed editor with find and replace, spell check and printing.
- Code is coloured in more than 20 languages, and JSON, XML, YAML, TOML and CSV files are checked for mistakes as
  you type.

## Settings

- Choose what each type of file opens with when you double-click it in Looker: Looker, the Windows default or
  another app.
- Pick from five themes, change the text size and the spacing between rows, and set your own key for almost every command.
- Screen readers can name and use every control.

## Formats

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

## Keys

You can change most of these in Settings > Keybinds.

**File explorer**

| Key | Action |
|---|---|
| `Alt+Space` | Search files and commands |
| `Space` | Open the Inspector |
| `Ctrl+T`, `Ctrl+W` | New tab, close tab |
| `Ctrl+Alt+arrow` | Split the window |
| `Ctrl+F` | Search the folder |
| `F2`, `Delete` | Rename, delete |
| `Ctrl+Z` | Undo |
| `Ctrl+,` | Settings |

**Viewer**

| Key | Action |
|---|---|
| `←` `→` | Previous / next file |
| Wheel, `Ctrl+0`, `Ctrl+1` | Zoom, fit, 100 % |
| `F11`, `F5`, `Space` | Full screen, slideshow, play / pause |
| `Ctrl+I`, `Ctrl+Shift+T` | Info panel, thumbnails |
| `E`, `Ctrl+R` | Edit, rotate |

## Build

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

The code is in `native/src`. Looker draws its own interface with Direct2D and DirectWrite.

## Licence

Looker's code is under the [GNU General Public License, version 3](LICENSE). The Looker and VEIL names and logos aren't
covered by it, so give a modified version its own name and icon if you share it. The fonts, icons and libraries Looker
uses keep their own licences, which you can read in Settings > About.
