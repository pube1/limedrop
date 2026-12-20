<div align="center">

<img src="ui/logo.png" alt="Limedrop" width="112" />

# Limedrop

**Download any video you can play in your browser — fast, with one click.**

A free, IDM-style video downloader for Windows: a small desktop app plus a Chrome / Edge extension.
Built in Rust. No accounts, nothing leaves your PC.

[**⬇ Download for Windows**](../../releases/latest) · [Features](#features) · [How it works](#how-it-works) · [Build from source](#build-from-source) · [Türkçe](#türkçe)

</div>

---

## Features

- **Download button on every video.** Hover a video on any site and click **Download**. It also works on videos inside embedded players (iframes).
- **Fast.** Files are split into parts and downloaded over several connections at once, like IDM. Idle connections take over the slow ones' work.
- **Pause and resume.** Downloads survive app restarts. If a link expires, Limedrop picks it up again when you replay the video.
- **The right video, every time.** It understands Instagram, TikTok, YouTube and X feeds, where the page preloads the next videos, and always downloads the one you clicked.
- **YouTube, even when YouTube pushes back.** Limedrop downloads YouTube videos directly when it can. When
  YouTube blocks that (a "not a bot" check, or a file that stops after the first minute), it hands the video to
  [yt-dlp](https://github.com/yt-dlp/yt-dlp) instead, automatically. You still get one MP4 in the same list.
- **HLS, DASH, separate audio tracks:** merged into a single MP4 with FFmpeg, without re-encoding.
- **Starts with Windows (optional).** It sits quietly in the tray so the browser button always works.
- **Update notifications.** The app tells you when a new version is out.
- **Turkish and English.** Follows your Windows language.
- **Private by design.** Everything runs on `127.0.0.1`. Nothing is uploaded anywhere.

> DRM-protected streams (Netflix, Disney+, Spotify…) are out of scope and will not download.

## Install

1. Download **`Limedrop_x.y.z_x64-setup.exe`** from the [latest release](../../releases/latest) and run it.
   No admin rights needed. It installs for your user only.
   - The installer isn't code-signed, so Windows may say *"Windows protected your PC"*. Click **More info → Run anyway**.
2. Open Limedrop. It walks you through adding the browser extension, which takes about 20 seconds:
   click **Set up in Chrome** (or Edge), paste the copied address into the address bar, turn on **Developer mode**
   and drag the opened `extension` folder onto the page.
3. Choose whether Limedrop should start with Windows. You can change this later in **Settings**.

That's it. Play a video, hover it and press **Download**.

### FFmpeg (optional, recommended)

Plain MP4 files download without anything else. For HLS/DASH streams and videos with a separate audio track,
Limedrop needs [FFmpeg](https://www.gyan.dev/ffmpeg/builds/). Put it on your `PATH`, or set its location in
**Settings → FFmpeg**.

```powershell
winget install Gyan.FFmpeg
```

### Updating

Limedrop checks this repository's releases when it starts and every few hours. When a new version is out, a banner
appears with a **Download** button. Run the new installer over the old one: settings and downloads are kept.
You can also check by hand in **Settings → App → Check for updates**.

### Uninstalling

**Windows Settings → Apps → Limedrop → Uninstall**, then remove the extension from `chrome://extensions`.
Your settings and download history are in `%LOCALAPPDATA%\tool53`. Delete that folder for a clean slate.

---

## How it works

```text
 Browser                                   Your PC
┌──────────────────────────┐            ┌──────────────────────────────────────────┐
│ Limedrop extension (MV3) │  pair via  │ tool53-native-host.exe                   │
│  • watches media requests├───────────►│  (Chrome native messaging, hands out the │
│  • Download button on    │            │   local token + port)                    │
│    every <video>         │            └──────────────────────────────────────────┘
│                          │  HTTP/JSON  ┌─────────────────────────────────────────┐
│                          ├───────────►│ Limedrop desktop app (Tauri v2)          │
└──────────────────────────┘ 127.0.0.1  │  • axum server (token + origin checks)   │
                                        │  • SQLite queue, pause/resume            │
                                        │  • parallel ranged downloader            │
                                        │  • FFmpeg remux / merge                  │
                                        └──────────────────────────────────────────┘
```

1. The extension sees media requests (`chrome.webRequest`) and remembers them per tab, with the cookies,
   referer and user agent needed to fetch them again. Nothing downloads until you click.
2. When you click **Download** on a video, the extension works out which captured stream belongs to *that*
   `<video>`. It uses the page's own data where it can (Instagram asset ids, TikTok file keys, YouTube ids),
   then falls back to timing.
3. The desktop app probes the file, splits it into ranges and downloads them in parallel straight into the
   final file. HLS/DASH and separate audio and video tracks go through FFmpeg with `-c copy`.

### YouTube and yt-dlp

YouTube increasingly refuses direct downloads to clients that can't solve its JavaScript challenges: it asks to
"sign in to confirm you're not a bot", or serves only about the first minute of a file and answers `403` after that.

1. Limedrop first tries its own resolver. Before queueing anything it reads the start, middle and end of each
   stream, so a file that would be cut off is never started (no half-empty files).
2. If YouTube blocks it, the extension queues the page as a **yt-dlp** download instead. The app runs yt-dlp
   in the background with a progress bar like any other download; pause, resume and delete work as usual.
3. yt-dlp is only used for this. The first time it's needed, the app downloads `yt-dlp.exe` from its official
   GitHub release into `%LOCALAPPDATA%\tool53\tools`, checks it against the published SHA-256 sum, and refreshes
   it every few days. To solve YouTube's challenges yt-dlp needs a JavaScript runtime: Node.js is used if it is
   installed, otherwise Deno (about 45 MB, also verified) is downloaded once.
4. Only YouTube URLs are ever passed to yt-dlp, after `--`, with `--no-config`. A transient `403` is retried
   and resumes from the partial file.

### Security

- The server only listens on `127.0.0.1`. Every request needs a 256-bit token, compared in constant time,
  and an allowed `Origin`: the Limedrop extension ID or the app itself.
- The token never appears in URLs. The extension gets it from the native messaging host, which checks the
  calling extension's ID first.
- The on-video button lives in a closed shadow root and ignores script-generated clicks, so a web page can't
  start downloads by itself.
- Downloads only start when you click.

---

## Build from source

**Requirements:** Rust (stable, MSVC toolchain), Node.js 22+, WebView2 (built into Windows 10/11).

```powershell
npm install                       # Tauri CLI, used for packaging
cargo run -p tool53-desktop       # run the app in development
```

The extension is embedded in the app at build time. Use **Set up in Chrome** in the app, or load `extension/`
unpacked.

### Tests

```powershell
npm test                                               # extension + UI (node:test)
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

### Build the installer

```powershell
powershell -ExecutionPolicy Bypass -File scripts/build-installer.ps1
```

Output: `target\release\bundle\nsis\Limedrop_<version>_x64-setup.exe`. The script builds the native messaging
host first and packs it next to the app, using the extra bundle settings in `src-tauri/tauri.bundle.conf.json`.

### Releasing a new version

1. Bump `version` in the root `Cargo.toml` and `src-tauri/tauri.conf.json`.
2. Build the installer (above).
3. Create a GitHub release tagged `vX.Y.Z` and attach the `-setup.exe`. Running apps will show the update
   banner.

> The update check reads `https://api.github.com/repos/pube1/limedrop/releases/latest`. To point a fork at its
> own releases, change `UPDATE_REPO` in `src-tauri/src/update_check.rs`.

### Project layout

```text
crates/downloader   probe, parallel ranged I/O, work stealing, FFmpeg HLS/DASH/mux
crates/queue        SQLite (WAL) queue, progress flushing, If-Range resume, settings
crates/server       axum server, auth/origin/CORS, SSE + WebSocket, native messaging host
src-tauri           desktop app: tray, autostart, update check, embedded extension
ui                  desktop UI (plain ES modules, no bundler)
extension           Chrome MV3 extension
branding            logo sources and icon generator (python branding/build_icons.py)
scripts             installer build script
```

> **Naming note:** the project started as *Tool53*. Internal names were kept so existing installs keep working:
> binaries `tool53-*`, the data folder `%LOCALAPPDATA%\tool53`, the native host `com.tool53.host`, the app
> identifier `com.tool53.desktop`, the `TOOL53_*` environment variables and the fixed extension ID
> `mojnecnfeaohphnjpmliegnkgcjggjeg`.

---

## Türkçe

**Limedrop**, tarayıcıda oynatabildiğin videoları tek tıkla indiren ücretsiz bir Windows uygulaması.
IDM gibi dosyayı parçalara bölüp aynı anda birden fazla bağlantıyla indirir.

**Kurulum**

1. [Son sürümden](../../releases/latest) `Limedrop_x.y.z_x64-setup.exe` dosyasını indirip çalıştır.
   Yönetici izni gerekmez.
   - "Bilgisayarınız korundu" uyarısı çıkarsa **Ek bilgi → Yine de çalıştır**'a tıkla. Kurulum dosyası imzasız
     olduğu için bu uyarı çıkıyor.
2. Limedrop'u aç. Eklenti kurulumunda adım adım yönlendirir (yaklaşık 20 saniye sürer).
3. Windows açılınca başlasın mı diye sorar. Bunu sonra **Ayarlar**'dan da değiştirebilirsin.

Sonra herhangi bir sitede videonun üstüne gel ve **İndir**'e bas. Yeni sürüm çıkınca uygulama haber verir.
HLS/DASH videolar ve ayrı ses izleri için FFmpeg gerekir (`winget install Gyan.FFmpeg`).

**YouTube:** Önce Limedrop'un kendi hızlı yöntemi denenir. YouTube engellerse ("bot olmadığını doğrula" ya da
ilk dakikadan sonra 403) video otomatik olarak [yt-dlp](https://github.com/yt-dlp/yt-dlp) ile indirilir. yt-dlp
ilk ihtiyaçta resmi sürümünden indirilir ve SHA-256 ile doğrulanır. Node.js yoksa bir kereliğine Deno da
(~45 MB) indirilir.

---

## License

Limedrop is released under the [MIT License](LICENSE). You can use, change and share it freely, including in
your own projects. Just keep the copyright notice and the license text.

Copyright © 2026 pube1

<sub>Respect the terms of the sites you use and the rights of content creators.</sub>
