<p align="left">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="brand/slices/looker_v4_full_white.png">
    <img src="brand/slices/looker_v4_full_black.png" alt="Looker" width="400">
  </picture>
</p>

Looker is a photo and file viewer for Windows 11 with a file explorer built in. The viewer is free, and Looker Pro
lets it take over from File Explorer.

<a href="https://apps.microsoft.com/detail/9NV130N4C2GZ?mode=direct">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://get.microsoft.com/images/en-us%20light.svg">
    <img src="https://get.microsoft.com/images/en-us%20dark.svg" alt="Get it from Microsoft" width="200">
  </picture>
</a>

You can also install it by opening `Looker.appinstaller` from the
[latest release](https://github.com/fayewave/Looker/releases/latest). A copy installed that way updates itself when
a new version comes out.

<img src="brand/screenshots/readme-viewer.jpg" alt="A photo in Looker, filling the window behind the file explorer" width="700">

## Viewer

- A file shows as soon as you open it, and Looker loads the next ones in the folder while you look at it.
- It opens 336 file types, including photos and camera RAW, video and audio, PDFs, Word, Excel and PowerPoint files,
  archives, 3D models and code.
- You can zoom to 25,600 %, go full screen, run a slideshow or step through a thumbnail strip.
- The info panel shows EXIF data and a histogram, and lets you edit a photo's title, keywords and rating.
- Press `E` to crop or straighten a photo and adjust its exposure and colour.
- Photos are colour managed, and an HDR display shows HDR photos and video at their full brightness.
- Pick the Black, Paper or Light theme. Screen readers can name and use every control.

<img src="brand/screenshots/readme-info.jpg" alt="The info panel and the thumbnail strip" width="700">

## File explorer

- The explorer sits beside the photo, with tabs, bookmarks, colour tags and thumbnails.
- Move, copy, rename and delete files with undo, and drag them to and from other apps.
- Type a field into the filter to narrow a folder down, such as `camera:x100`, `rating:4+` or `taken:2024`.

<img src="brand/screenshots/readme-explorer.jpg" alt="The file explorer beside a photo" width="700">

## Video and audio

- Looker plays 4K and HDR video, steps through it a frame at a time, jumps between chapters and shows subtitles
  in nearly any format.
- Audio files show their cover art beside a waveform or spectrogram, and you can loop part of a track.
- iPhone Live Photos and Android motion photos play their video.

<img src="brand/screenshots/readme-video.jpg" alt="A 4K video playing" width="700">

## Text and code

- Text and Markdown files open in a tabbed editor with find and replace, spell check and printing.
- Code is coloured in more than 20 languages, and JSON, XML, YAML, TOML and CSV files are checked for mistakes as
  you type.

## Looker Pro

<img src="brand/screenshots/readme-pro.jpg" alt="Looker Pro: two panes, each with its own preview" width="700">

With **Looker Pro**, folders, drives and Win+E open in Looker instead of File Explorer. It costs US$19.99 once,
works on two PCs and includes every Looker 3 update.

- Looker opens in under a tenth of a second, and a folder of 100,000 files lists in about the same time.
- Split the window into as many as twelve panes, each with its own preview.
- Search every drive by name. Looker keeps its own index, so results come back in a fraction of a second.
- Browse the Recycle Bin, phones and cameras, and use the items other apps add to Windows' right-click menu.
- Rename files in batches, make ZIP and 7z archives, see folder sizes and switch between every File Explorer view.

Buy a key on [veil.page](https://veil.page/looker/buy), then paste it into Settings > Looker Pro.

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

| Key | Action |
|---|---|
| `←` `→` | Previous / next (in a video: back / forward 5 seconds; `Shift+←` `Shift+→` for the previous / next file) |
| Wheel, `Ctrl+0`, `Ctrl+1` | Zoom, fit, 100 % |
| `F11`, `F5`, `Space` | Fullscreen, slideshow, play / pause |
| `Ctrl+E`, `Ctrl+I`, `Ctrl+Shift+T` | File explorer, info panel, thumbnails |
| `E`, `Ctrl+R` | Edit, rotate |
| `Delete`, `F2` | Delete, rename |
| `Ctrl+,` | Settings |

## Build

Windows 11, Rust (stable, MSVC), the Windows SDK and Developer Mode.

```powershell
cd native; cargo build --release; cargo test --release; cd ..
pwsh scripts/Publish-Native.ps1                # install the build as the Looker package
pwsh scripts/Build-NativePackage.ps1 -Store    # Microsoft Store upload
```
