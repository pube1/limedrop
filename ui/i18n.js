/**
 * Tiny translation layer for the desktop UI.
 *
 * The UI follows the Windows display language: Turkish when the system is Turkish,
 * English for every other language.
 *
 * In HTML, mark elements with:
 *   data-i18n="key"              -> textContent
 *   data-i18n-html="key"         -> innerHTML (only for trusted strings from this file)
 *   data-i18n-title="key"        -> title attribute
 *   data-i18n-aria-label="key"   -> aria-label attribute
 *   data-i18n-placeholder="key"  -> placeholder attribute
 */

export const SUPPORTED_LANGUAGES = ["en", "tr"];

const MESSAGES = {
  en: {
    "app.title": "Limedrop — Video Downloader",
    "window.minimize": "Minimize",
    "window.maximize": "Maximize / Restore",
    "window.close": "Close",
    "brand.subtitle": "Parallel Media Downloader",
    "nav.aria": "Primary views",
    "nav.downloads": "Downloads",
    "nav.settings": "Settings",
    "theme.toLight": "Switch to light theme",
    "theme.toDark": "Switch to dark theme",
    "conn.connected": "Connected",
    "conn.detail": "Live connection to the local server ({mode}, 127.0.0.1:{port})",
    "conn.detailNoPort": "Live connection to the local server ({mode})",
    "conn.connecting": "Connecting...",
    "conn.reconnecting": "Reconnecting...",
    "conn.offline": "Offline",
    "conn.failed": "Could not connect to local Limedrop backend.",

    "downloads.refresh": "Refresh",
    "downloads.refreshFailed": "Failed to refresh downloads",
    "downloads.emptyTitle": "No downloads yet",
    "downloads.emptyBody": "Play a video in your browser, then click the Download button in its top-right corner (it appears when you point at the video).",
    "downloads.emptyFirstTime":
      "Play a video in your browser, then click the <strong>Download</strong> button in its top-right corner (it appears when you point at the video). First time? Open <strong>Settings → Browser Extension</strong> to install the extension.",
    "stats.items.one": "{n} item",
    "stats.items.other": "{n} items",
    "stats.active": "{n} active",

    "status.queued": "Queued",
    "status.probing": "Preparing",
    "status.downloading": "Downloading",
    "status.paused": "Paused",
    "status.completed": "Completed",
    "status.completedMuxed": "Completed",
    "status.muxing": "Joining video + audio...",
    "status.failed": "Failed",
    "status.expired": "Link Expired",
    "status.cancelled": "Cancelled",
    "tag.muxed": "MP4",
    "tag.pair": "Video + Audio",
    "tag.video": "Video",
    "tag.audio": "Audio only",
    "card.unknownSize": "Unknown",
    "card.eta": "ETA {eta}",
    "card.pause": "Pause",
    "card.resume": "Resume",
    "card.retry": "Retry",
    "card.openFolder": "Open Folder",
    "card.delete": "Delete",
    "card.actionFailed": "Operation failed",
    "card.linkExpired": "Link expired: play the video on the page again",

    "app.title": "App",
    "app.version": "Version",
    "app.autostart": "Start Limedrop when Windows starts",
    "app.autostartHint": "Opens quietly in the tray at sign-in, so the extension can always reach it.",
    "app.autostartOn": "Limedrop will start with Windows.",
    "app.autostartOff": "Limedrop won't start with Windows.",
    "app.autostartFailed": "Couldn't change the startup setting.",
    "update.check": "Check for updates",
    "update.checking": "Checking…",
    "update.upToDate": "You're on the latest version.",
    "update.unknown": "Couldn't check for updates right now.",
    "update.available": "Limedrop {version} is available (you have {current}).",
    "update.download": "Download",
    "update.later": "Later",
    "autostartPrompt.title": "Start Limedrop with Windows?",
    "autostartPrompt.body": "Limedrop needs to be running for the browser's Download button to work. It can start quietly in the tray whenever you turn on your PC.",
    "autostartPrompt.yes": "Yes, start it",
    "autostartPrompt.no": "No thanks",
    "autostartPrompt.note": "You can change this any time in Settings.",
    "ext.title": "Browser Extension",
    "ext.desc": "Install or update the Limedrop extension in Chrome or Edge. Takes about 20 seconds.",
    "ext.setupChrome": "Set up in Chrome",
    "ext.setupEdge": "Set up in Edge",
    "ext.step1":
      "Click a button above. Limedrop opens the extension folder and the browser, and copies the extensions page address.",
    "ext.step2":
      "Paste the address into the browser's address bar (<strong>Ctrl+V</strong>, then <strong>Enter</strong>) and turn on <strong>Developer mode</strong> in the top-right corner.",
    "ext.step3":
      "Drag the opened <code>extension</code> folder onto the extensions page (or click <strong>Load unpacked</strong> and pick it).",
    "ext.updateHint":
      "Updates are automatic: after you update Limedrop, the extension refreshes itself within a few minutes. Reload open tabs to get the new Download button.",
    "ext.ready": "Extension folder ready: {path}.",
    "ext.nextCopied":
      "{page} was copied: paste it into the browser's address bar (Ctrl+V, Enter), turn on Developer mode and drag the folder onto the page.",
    "ext.nextNotCopied":
      "Open {page} in the browser's address bar, turn on Developer mode and drag the folder onto the page.",
    "ext.browserNotFound":
      "Browser not found automatically: open it yourself, go to {page}, turn on Developer mode and load the folder.",
    "ext.prepareFailed": "Failed to prepare the extension",
    "ext.statusConnected": "Extension connected{version}.",
    "ext.statusInstalled": "Extension installed{version}. Open your browser to connect it.",
    "ext.statusMissing": "Extension not detected.",

    "gate.badge": "Required step",
    "gate.title": "Install the Limedrop browser extension",
    "gate.reasonMissing":
      "Limedrop catches videos from the browser, so it can't work without its extension. Install it once and this screen goes away by itself.",
    "gate.reasonStale":
      "Limedrop hasn't heard from its extension for over a week. It may have been removed from the browser. Open your browser, or install the extension again below.",
    "gate.waiting": "Waiting for the extension to connect…",
    "gate.skip": "Skip for now",

    "settings.title": "Download Settings",
    "settings.desc": "Changes apply right away.",
    "settings.registerHost": "Re-register browser connection",
    "settings.registerHostOk": "Chrome Native Messaging host registered.",
    "settings.registerHostFailed": "Failed to register Native Host",
    "settings.downloadDir": "Download folder",
    "settings.maxConcurrent": "Downloads at the same time",
    "settings.parts": "Connections per download",
    "settings.maxRetries": "Retries per piece",
    "settings.serverPort": "Local port",
    "settings.ffmpegPath": "FFmpeg location",
    "settings.ffmpegHint": "Needed to join separate video and audio into one MP4. Leave empty to find it automatically.",
    "settings.ffmpegPlaceholder": "Find automatically",
    "settings.extensionIds": "Allowed extension IDs",
    "settings.extensionIdsHint": "Only for a self-built copy of the extension. Comma-separated.",
    "settings.save": "Save Settings",
    "settings.saved": "Settings saved and applied live.",
    "settings.saveFailed": "Failed to save settings",
    "settings.registerHostHint": "Use this if the extension says the app isn't running even though it is.",
    "settings.maxConcurrentHint": "How many videos download at once. Others wait in line.",
    "settings.advanced": "Advanced settings",
    "settings.advancedWarning": "You don't need to change these. Wrong values can slow down or break downloads.",
    "settings.partsHint": "Each file is split into this many pieces that download in parallel.",
    "settings.maxRetriesHint": "How many times a failed piece is retried before the download fails.",
    "settings.serverPortHint": "Port of the built-in server the extension talks to (127.0.0.1).",
    "tag.hls": "Video",
    "tag.dash": "Video",
    "tag.ytdlp": "YouTube · yt-dlp",
    "card.failedGeneric": "Download failed. Try again; if it keeps failing, play the video on the page again and resend it.",
    "card.technicalDetails": "Technical details",
    "err.network": "Can't reach Limedrop's built-in server. Restart the app.",
    "err.invalid_request": "Some values aren't valid: {detail}",
    "err.not_found": "That download no longer exists. Refresh the list.",
    "err.invalid_state": "That can't be done in the download's current state.",
    "err.unauthorized": "Connection was refused. Restart the app.",
    "err.forbidden_origin": "Connection was refused. Restart the app.",
    "err.internal_error": "Something went wrong inside Limedrop. Try again.",
    "err.withDetail": "{message} ({detail})",
  },
  
  tr: {
    "app.title": "Limedrop — Video İndirici",
    "window.minimize": "Küçült",
    "window.maximize": "Büyüt / Geri al",
    "window.close": "Kapat",
    "brand.subtitle": "Paralel Medya İndirici",
    "nav.aria": "Ana görünümler",
    "nav.downloads": "İndirmeler",
    "nav.settings": "Ayarlar",
    "theme.toLight": "Açık temaya geç",
    "theme.toDark": "Koyu temaya geç",
    "conn.connected": "Bağlı",
    "conn.detail": "Yerel sunucuya canlı bağlantı ({mode}, 127.0.0.1:{port})",
    "conn.detailNoPort": "Yerel sunucuya canlı bağlantı ({mode})",
    "conn.connecting": "Bağlanıyor...",
    "conn.reconnecting": "Yeniden bağlanıyor...",
    "conn.offline": "Çevrimdışı",
    "conn.failed": "Yerel Limedrop sunucusuna bağlanılamadı.",

    "downloads.refresh": "Yenile",
    "downloads.refreshFailed": "İndirmeler yenilenemedi",
    "downloads.emptyTitle": "Henüz indirme yok",
    "downloads.emptyBody": "Tarayıcıda bir video oynat, sonra sağ üst köşesindeki İndir butonuna bas (fareyle videonun üstüne gelince çıkar).",
    "downloads.emptyFirstTime":
      "Tarayıcıda bir video oynat, sonra sağ üst köşesindeki <strong>İndir</strong> butonuna bas (fareyle videonun üstüne gelince çıkar). İlk kez mi kullanıyorsun? Eklentiyi kurmak için <strong>Ayarlar → Tarayıcı Eklentisi</strong> bölümünü aç.",
    "stats.items.one": "{n} öğe",
    "stats.items.other": "{n} öğe",
    "stats.active": "{n} aktif",

    "status.queued": "Sırada",
    "status.probing": "Hazırlanıyor",
    "status.downloading": "İndiriliyor",
    "status.paused": "Duraklatıldı",
    "status.completed": "Tamamlandı",
    "status.completedMuxed": "Tamamlandı",
    "status.muxing": "Görüntü ve ses birleştiriliyor...",
    "status.failed": "Başarısız",
    "status.expired": "Linkin süresi doldu",
    "status.cancelled": "İptal edildi",
    "tag.muxed": "MP4",
    "tag.pair": "Video + Ses",
    "tag.video": "Video",
    "tag.audio": "Sadece ses",
    "card.unknownSize": "Bilinmiyor",
    "card.eta": "Kalan {eta}",
    "card.pause": "Duraklat",
    "card.resume": "Devam et",
    "card.retry": "Tekrar dene",
    "card.openFolder": "Klasörü aç",
    "card.delete": "Sil",
    "card.actionFailed": "İşlem başarısız",
    "card.linkExpired": "Linkin süresi doldu: videoyu sayfada tekrar oynat",

    "app.title": "Uygulama",
    "app.version": "Sürüm",
    "app.autostart": "Windows açılınca Limedrop'u başlat",
    "app.autostartHint": "Oturum açınca simge durumunda sessizce açılır, eklenti uygulamaya hep ulaşabilir.",
    "app.autostartOn": "Limedrop Windows ile birlikte açılacak.",
    "app.autostartOff": "Limedrop Windows ile birlikte açılmayacak.",
    "app.autostartFailed": "Başlangıç ayarı değiştirilemedi.",
    "update.check": "Güncellemeleri denetle",
    "update.checking": "Denetleniyor…",
    "update.upToDate": "En son sürümü kullanıyorsun.",
    "update.unknown": "Şu an güncellemeler denetlenemedi.",
    "update.available": "Limedrop {version} çıktı (sende {current} var).",
    "update.download": "İndir",
    "update.later": "Sonra",
    "autostartPrompt.title": "Limedrop Windows ile açılsın mı?",
    "autostartPrompt.body": "Tarayıcıdaki İndir düğmesinin çalışması için Limedrop'un açık olması gerekir. Bilgisayarı her açtığında simge durumunda sessizce başlayabilir.",
    "autostartPrompt.yes": "Evet, başlat",
    "autostartPrompt.no": "Hayır, gerek yok",
    "autostartPrompt.note": "Bunu istediğin zaman Ayarlar'dan değiştirebilirsin.",
    "ext.title": "Tarayıcı Eklentisi",
    "ext.desc": "Limedrop eklentisini Chrome veya Edge'e kur ya da güncelle. Yaklaşık 20 saniye sürer.",
    "ext.setupChrome": "Chrome'a kur",
    "ext.setupEdge": "Edge'e kur",
    "ext.step1":
      "Yukarıdaki butonlardan birine bas. Limedrop eklenti klasörünü ve tarayıcıyı açar, eklentiler sayfasının adresini de panoya kopyalar.",
    "ext.step2":
      "Adresi tarayıcının adres çubuğuna yapıştır (<strong>Ctrl+V</strong>, sonra <strong>Enter</strong>) ve sağ üstten <strong>Geliştirici modu</strong>nu aç.",
    "ext.step3":
      "Açılan <code>extension</code> klasörünü eklentiler sayfasına sürükle (ya da <strong>Paketlenmemiş öğe yükle</strong>'ye basıp klasörü seç).",
    "ext.updateHint":
      "Güncellemeler otomatik: Limedrop'u güncelledikten sonra eklenti birkaç dakika içinde kendini yeniler. Yeni İndir butonu için açık sekmeleri yenile.",
    "ext.ready": "Eklenti klasörü hazır: {path}.",
    "ext.nextCopied":
      "{page} panoya kopyalandı: tarayıcının adres çubuğuna yapıştır (Ctrl+V, Enter), Geliştirici modunu aç ve klasörü sayfaya sürükle.",
    "ext.nextNotCopied":
      "Tarayıcının adres çubuğuna {page} yaz, Geliştirici modunu aç ve klasörü sayfaya sürükle.",
    "ext.browserNotFound":
      "Tarayıcı otomatik bulunamadı: kendin aç, {page} adresine git, Geliştirici modunu aç ve klasörü yükle.",
    "ext.prepareFailed": "Eklenti hazırlanamadı",
    "ext.statusConnected": "Eklenti bağlı{version}.",
    "ext.statusInstalled": "Eklenti kurulu{version}. Bağlanması için tarayıcını aç.",
    "ext.statusMissing": "Eklenti algılanmadı.",

    "gate.badge": "Zorunlu adım",
    "gate.title": "Limedrop tarayıcı eklentisini kur",
    "gate.reasonMissing":
      "Limedrop videoları tarayıcıdan yakalar, bu yüzden eklentisi olmadan çalışamaz. Bir kere kur, bu ekran kendiliğinden kapanır.",
    "gate.reasonStale":
      "Limedrop bir haftadan uzun süredir eklentisinden haber alamadı. Eklenti tarayıcıdan kaldırılmış olabilir. Tarayıcını aç ya da eklentiyi aşağıdan tekrar kur.",
    "gate.waiting": "Eklentinin bağlanması bekleniyor…",
    "gate.skip": "Şimdilik geç",

    "settings.title": "İndirme Ayarları",
    "settings.desc": "Değişiklikler hemen uygulanır.",
    "settings.registerHost": "Tarayıcı bağlantısını yenile",
    "settings.registerHostOk": "Chrome Native Messaging host kaydedildi.",
    "settings.registerHostFailed": "Native Host kaydedilemedi",
    "settings.downloadDir": "İndirme klasörü",
    "settings.maxConcurrent": "Aynı anda indirme",
    "settings.parts": "İndirme başına bağlantı",
    "settings.maxRetries": "Parça başına deneme",
    "settings.serverPort": "Yerel port",
    "settings.ffmpegPath": "FFmpeg konumu",
    "settings.ffmpegHint": "Ayrı gelen görüntü ve sesi tek MP4'te birleştirmek için gerekli. Boş bırakırsan otomatik bulunur.",
    "settings.ffmpegPlaceholder": "Otomatik bul",
    "settings.extensionIds": "İzin verilen eklenti kimlikleri",
    "settings.extensionIdsHint": "Sadece eklentinin kendi derlediğin bir kopyası için. Virgülle ayır.",
    "settings.save": "Ayarları Kaydet",
    "settings.saved": "Ayarlar kaydedildi ve anında uygulandı.",
    "settings.saveFailed": "Ayarlar kaydedilemedi",
    "settings.registerHostHint": "Uygulama açık olduğu halde eklenti “uygulama açık mı?” diyorsa bunu dene.",
    "settings.maxConcurrentHint": "Aynı anda kaç video insin. Diğerleri sırada bekler.",
    "settings.advanced": "Gelişmiş ayarlar",
    "settings.advancedWarning": "Bunlara dokunman gerekmez. Yanlış değerler indirmeleri yavaşlatabilir ya da bozabilir.",
    "settings.partsHint": "Her dosya bu kadar parçaya bölünüp paralel indirilir.",
    "settings.maxRetriesHint": "Başarısız olan bir parça, indirme hata vermeden önce kaç kez yeniden denensin.",
    "settings.serverPortHint": "Eklentinin konuştuğu dahili sunucunun portu (127.0.0.1).",
    "tag.hls": "Video",
    "tag.dash": "Video",
    "tag.ytdlp": "YouTube · yt-dlp",
    "card.failedGeneric": "İndirme başarısız oldu. Tekrar dene; yine olmazsa videoyu sayfada tekrar oynatıp yeniden gönder.",
    "card.technicalDetails": "Teknik ayrıntı",
    "err.network": "Limedrop'un dahili sunucusuna ulaşılamıyor. Uygulamayı yeniden başlat.",
    "err.invalid_request": "Bazı değerler geçersiz: {detail}",
    "err.not_found": "Bu indirme artık yok. Listeyi yenile.",
    "err.invalid_state": "İndirmenin şu anki durumunda bu yapılamaz.",
    "err.unauthorized": "Bağlantı reddedildi. Uygulamayı yeniden başlat.",
    "err.forbidden_origin": "Bağlantı reddedildi. Uygulamayı yeniden başlat.",
    "err.internal_error": "Limedrop'ta bir şeyler ters gitti. Tekrar dene.",
    "err.withDetail": "{message} ({detail})",
  },
  
};

let currentLanguage = "en";

/** Maps any locale tag ("tr-TR", "tr", "en-US", "de") to a supported UI language. */
export function resolveLanguage(locale) {
  const tag = String(locale || "").trim().toLowerCase();
  return tag === "tr" || tag.startsWith("tr-") || tag.startsWith("tr_") ? "tr" : "en";
}

export function setLanguage(lang) {
  currentLanguage = SUPPORTED_LANGUAGES.includes(lang) ? lang : "en";
  return currentLanguage;
}

export function getLanguage() {
  return currentLanguage;
}

export function t(key, params = {}) {
  const table = MESSAGES[currentLanguage] || MESSAGES.en;
  const template = table[key] ?? MESSAGES.en[key] ?? key;
  return template.replace(/\{(\w+)\}/g, (match, name) =>
    Object.prototype.hasOwnProperty.call(params, name) ? String(params[name]) : match,
  );
}

/** Applies translations to every element marked with a data-i18n* attribute. */
export function applyTranslations(root = globalThis.document) {
  if (!root?.querySelectorAll) return;
  const bindings = [
    ["data-i18n", (el, text) => (el.textContent = text)],
    ["data-i18n-html", (el, text) => (el.innerHTML = text)],
    ["data-i18n-title", (el, text) => el.setAttribute("title", text)],
    ["data-i18n-aria-label", (el, text) => el.setAttribute("aria-label", text)],
    ["data-i18n-placeholder", (el, text) => el.setAttribute("placeholder", text)],
  ];
  for (const [attr, apply] of bindings) {
    for (const el of root.querySelectorAll(`[${attr}]`)) {
      apply(el, t(el.getAttribute(attr)));
    }
  }
  const doc = root.documentElement ? root : root.ownerDocument;
  if (doc?.documentElement) {
    doc.documentElement.setAttribute("lang", currentLanguage);
    doc.title = t("app.title");
  }
}

/**
 * Picks the UI language: the Windows display language reported by the desktop
 * app first, then the WebView's own language as a fallback.
 */
export async function detectLanguage(invoke) {
  if (typeof invoke === "function") {
    try {
      const sys = await invoke("get_system_language");
      if (sys) return resolveLanguage(sys);
    } catch {
      // fall through to the WebView language
    }
  }
  const nav = globalThis.navigator;
  return resolveLanguage(nav?.languages?.[0] || nav?.language || "en");
}

export const __MESSAGES_FOR_TESTS = MESSAGES;
