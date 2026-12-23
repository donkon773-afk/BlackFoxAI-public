# BlackFox Atlas

**English** · [Русский](README.ru.md)

A lightweight window for the [interactive BlackFox atlas](../docs/guide/README.md). One exe under a megabyte, nothing to install: the English, Ukrainian and Russian pages are already inside.

**Download:** [BlackFoxAtlas.exe](https://github.com/donkon773-afk/BlackFoxAI-public/releases/tag/atlas-v0.1.0) for Windows 10 and 11 (x64). The file is not signed, so Windows SmartScreen may show a warning. The SHA-256 checksum is on the release page.

## What it does

- Opens the atlas without a browser or internet access. Only the custom fonts (Google Fonts) come from the network; without it, system fonts are used.
- Remembers the language, background color, window size and position. On Windows 11 the title bar takes the color of the atlas.
- Keeps you in the same section when you switch languages.
- Opens external links in your regular browser.
- Opens no network ports.

Keys: `F11` full screen, `Esc` leave it, `Ctrl+F` find, `Ctrl` with the wheel to zoom, `F5` reload.

## Update the atlas without rebuilding

Put a folder named `atlas` next to the exe with `atlas.en.html`, `atlas.uk.html` or `atlas.ru.html` inside. These files take priority over the built-in ones. `F5` shows an edit right away.

## Build

```powershell
.\make.ps1
```

You need Rust and the Visual Studio build tools. The finished program appears in `dist`. The pages come from `docs/guide/atlas`.

Running it requires the Microsoft Edge WebView2 Runtime, which is already part of Windows 11. The code is written for macOS and Linux too, but it has only been tested on Windows 11.

Settings are stored in `%LOCALAPPDATA%\BlackFox\Atlas`. Delete that folder to reset them.

MIT license. Bundled libraries and their licenses: [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt).
