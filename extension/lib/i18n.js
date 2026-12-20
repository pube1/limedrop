/**
 * Popup texts. Turkish when the browser UI is Turkish, English otherwise
 * (same rule as the desktop app).
 */

const MESSAGES = {
  en: {
    subtitle: "Captured on this tab",
    pairing: "Pairing...",
    connected: "Connected",
    connectedPort: "Connected :{port}",
    offline: "Offline",
    refresh: "Refresh",
    clear: "Clear",
    preserveRange: "Turn on if YouTube downloads fail",
    video: "Video",
    audioOnly: "Audio only",
    preserveRangeHint:
      "Leave this off normally. If YouTube downloads fail or crawl, turn it on and play the video again. (Keeps YouTube's range= parameter and sends a Range header.)",
    loading: "Loading captured streams...",
    noTab: "No active browser tab found.",
    emptyTitle: "Nothing captured yet",
    emptyBody: "Play a video on this page and it will show up here. You can also use the Download button that appears on the video itself.",
    streamsOne: "{n} stream",
    streamsOther: "{n} streams",
    download: "Download",
    sending: "Sending...",
    queued: "Queued ✓",
    retry: "Retry",
    sendFailed: "Failed to send download request",
    linkExpired: "Link expired: play the video on the page again",
    pair: "Video + Audio",
    unknownSize: "Unknown size",
    capturedMedia: "Captured media",
    openApp: "Is the Limedrop desktop app running?",
  },
  tr: {
    subtitle: "Bu sekmede yakalananlar",
    pairing: "Eşleşiyor...",
    connected: "Bağlı",
    connectedPort: "Bağlı :{port}",
    offline: "Çevrimdışı",
    refresh: "Yenile",
    clear: "Temizle",
    preserveRange: "YouTube indirmeleri takılırsa aç",
    video: "Video",
    audioOnly: "Sadece ses",
    preserveRangeHint:
      "Normalde kapalı kalsın. YouTube indirmeleri hata veriyor ya da çok yavaşsa aç ve videoyu tekrar oynat. (YouTube'un range= parametresini korur, Range başlığı gönderir.)",
    loading: "Yakalanan akışlar yükleniyor...",
    noTab: "Aktif sekme bulunamadı.",
    emptyTitle: "Henüz bir şey yakalanmadı",
    emptyBody: "Bu sayfada bir video oynat, burada görünecek. Videonun üstünde çıkan İndir butonunu da kullanabilirsin.",
    streamsOne: "{n} akış",
    streamsOther: "{n} akış",
    download: "İndir",
    sending: "Gönderiliyor...",
    queued: "Kuyrukta ✓",
    retry: "Tekrar dene",
    sendFailed: "İndirme isteği gönderilemedi",
    linkExpired: "Linkin süresi doldu: videoyu sayfada tekrar oynat",
    pair: "Video + Ses",
    unknownSize: "Boyut bilinmiyor",
    capturedMedia: "Yakalanan medya",
    openApp: "Limedrop masaüstü uygulaması açık mı?",
  },
};

export function resolveLanguage(locale) {
  return /^tr(\b|[-_])/i.test(String(locale || "")) ? "tr" : "en";
}

function browserLocale() {
  try {
    if (globalThis.chrome?.i18n?.getUILanguage) return chrome.i18n.getUILanguage();
  } catch {
    // ignore
  }
  return globalThis.navigator?.language || "en";
}

let lang = resolveLanguage(browserLocale());

export function setLanguage(next) {
  lang = MESSAGES[next] ? next : "en";
}

export function getLanguage() {
  return lang;
}

export function t(key, params = {}) {
  const template = MESSAGES[lang]?.[key] ?? MESSAGES.en[key] ?? key;
  return template.replace(/\{(\w+)\}/g, (m, name) => (name in params ? String(params[name]) : m));
}

export const __MESSAGES_FOR_TESTS = MESSAGES;
