import test from "node:test";
import assert from "node:assert/strict";

import { detectSite, isHostOrSubdomain, normalizeCapturedStream } from "../lib/sites.js";
import { groupStreamsIntoEntries, preferEntriesFromFrame } from "../lib/pairing.js";

test("Instagram normalization strips bytestart/byteend, separates video/mp4 and audio/mp4, and extracts efg/shortcode video_id", () => {
  const efg = Buffer.from(JSON.stringify({ xpv_asset_id: "9988776655" })).toString("base64");

  const igVideo = normalizeCapturedStream({
    tabId: 1,
    rawUrl: `https://scontent.cdninstagram.com/v/t66.30100-16/video_track.mp4?bytestart=0&byteend=65535&efg=${encodeURIComponent(efg)}&oh=abc`,
    contentType: "video/mp4",
    pageUrl: "https://www.instagram.com/reel/C9xYz123/",
    pageTitle: "Cool Reel • Instagram",
    capturedAt: 1000,
  });

  const igAudio = normalizeCapturedStream({
    tabId: 1,
    rawUrl: `https://scontent.cdninstagram.com/v/t66.30100-16/audio_track.mp4?bytestart=1024&byteend=4095&efg=${encodeURIComponent(efg)}&oh=abc`,
    contentType: "audio/mp4",
    pageUrl: "https://www.instagram.com/reel/C9xYz123/",
    capturedAt: 12000,
  });

  assert.equal(igVideo.site, "instagram");
  assert.equal(igVideo.kind, "video");
  assert.equal(igAudio.kind, "audio");
  assert.equal(igVideo.videoId, "ig_9988776655");
  assert.equal(igAudio.videoId, "ig_9988776655");
  assert.equal(igVideo.normalizedUrl.includes("bytestart"), false);
  assert.equal(igVideo.normalizedUrl.includes("byteend"), false);
  assert.equal(igAudio.normalizedUrl.includes("bytestart"), false);
  assert.equal(igAudio.normalizedUrl.includes("byteend"), false);
  assert.equal(igVideo.title, "Cool Reel");

  // Shortcode fallback when efg is absent
  const igShortcode = normalizeCapturedStream({
    tabId: 1,
    rawUrl: "https://instagram.fxxx.fbcdn.net/v/media.mp4?bytestart=0&byteend=500",
    contentType: "video/mp4",
    pageUrl: "https://www.instagram.com/reel/ShortCode99/",
    capturedAt: 2000,
  });
  assert.equal(igShortcode.videoId, "ig_ShortCode99");
});

test("YouTube normalization handles mime= stripping, range= stripping, clen fallbackUrl, and preserveRange toggle", () => {
  const ytVideoUrl =
    "https://rr1---sn-4g5e6nsd.googlevideo.com/videoplayback?id=o-ABC123&itag=137&mime=video%2Fmp4%3B+codecs%3D%22avc1.640028%22&clen=15728640&range=0-65535";
  const ytAudioUrl =
    "https://rr1---sn-4g5e6nsd.googlevideo.com/videoplayback?id=o-ABC123&itag=140&mime=audio%2Fmp4%3B+codecs%3D%22mp4a.40.2%22&clen=3145728&range=0-32767";

  const ytVideo = normalizeCapturedStream({
    tabId: 2,
    rawUrl: ytVideoUrl,
    contentType: "video/mp4",
    pageUrl: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
    pageTitle: "Demo Video - YouTube",
    capturedAt: 5000,
  });

  const ytAudio = normalizeCapturedStream({
    tabId: 2,
    rawUrl: ytAudioUrl,
    contentType: "audio/mp4",
    pageUrl: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
    capturedAt: 5100,
  });

  assert.equal(ytVideo.site, "youtube");
  assert.equal(ytVideo.kind, "video");
  assert.equal(ytAudio.kind, "audio");
  assert.equal(ytVideo.mime, "video/mp4");
  assert.equal(ytAudio.mime, "audio/mp4");
  assert.equal(ytVideo.videoId, "o-ABC123");
  assert.equal(ytVideo.expectedSize, 15728640);
  assert.equal(ytVideo.quality, "1080p");
  assert.equal(ytAudio.quality, "128kbps");
  assert.equal(ytVideo.title, "Demo Video");

  // Default strips range= and computes fallbackUrl with range=0-(clen-1)
  assert.equal(new URL(ytVideo.normalizedUrl).searchParams.has("range"), false);
  assert.equal(new URL(ytVideo.fallbackUrl).searchParams.get("range"), "0-15728639");

  // preserveRange: true retains range= on primary URL
  const preserved = normalizeCapturedStream(
    {
      tabId: 2,
      rawUrl: ytVideoUrl,
      contentType: "video/mp4",
      capturedAt: 5000,
    },
    { preserveRange: true },
  );
  assert.equal(new URL(preserved.normalizedUrl).searchParams.get("range"), "0-65535");

  // Without clen=, fallbackUrl preserves original range=
  const noClen = normalizeCapturedStream({
    tabId: 2,
    rawUrl:
      "https://rr2.googlevideo.com/videoplayback?ei=EI_999&itag=248&mime=video%2Fwebm&range=100-999",
    contentType: "video/webm",
    capturedAt: 5000,
  });
  assert.equal(noClen.videoId, "EI_999");
  assert.equal(new URL(noClen.normalizedUrl).searchParams.has("range"), false);
  assert.equal(new URL(noClen.fallbackUrl).searchParams.get("range"), "100-999");
});

test("X and generic site normalization extract video_id and resolution", () => {
  const xStream = normalizeCapturedStream({
    tabId: 3,
    rawUrl: "https://video.twimg.com/ext_tw_video/18123456789/pu/vid/avc1/1280x720/clip.mp4?tag=12",
    contentType: "video/mp4",
    pageUrl: "https://x.com/user/status/18123456789",
    capturedAt: 3000,
  });
  assert.equal(xStream.site, "x");
  assert.equal(xStream.videoId, "tw_18123456789");
  assert.equal(xStream.quality, "1280x720");
});

test("groupStreamsIntoEntries pairs by video_id, timestamp proximity <= 5000ms, and enforces tab/conflict boundaries", () => {
  const vidA = normalizeCapturedStream({
    tabId: 10,
    rawUrl: "https://rr1.googlevideo.com/videoplayback?id=VID_A&itag=137&mime=video%2Fmp4&clen=1000",
    contentType: "video/mp4",
    capturedAt: 1000,
  });
  const audA = normalizeCapturedStream({
    tabId: 10,
    rawUrl: "https://rr1.googlevideo.com/videoplayback?id=VID_A&itag=140&mime=audio%2Fmp4&clen=500",
    contentType: "audio/mp4",
    capturedAt: 15000, // > 5000ms apart, paired via shared videoId
  });

  // Generic streams without explicit videoId, within 5000ms -> paired
  const genVid = normalizeCapturedStream({
    tabId: 10,
    rawUrl: "https://media.example.org/movie_hd.mp4",
    contentType: "video/mp4",
    contentLength: 2000,
    capturedAt: 20000,
  });
  const genAud = normalizeCapturedStream({
    tabId: 10,
    rawUrl: "https://media.example.org/soundtrack.m4a",
    contentType: "audio/mp4",
    contentLength: 500,
    capturedAt: 23000,
  });

  // Different tab -> NOT paired
  const otherTabAud = normalizeCapturedStream({
    tabId: 99,
    rawUrl: "https://media.example.org/other_audio.m4a",
    contentType: "audio/mp4",
    capturedAt: 20500,
  });

  // Conflicting explicit videoIds within 5000ms -> NOT paired
  const conflictVid = normalizeCapturedStream({
    tabId: 11,
    rawUrl: "https://rr1.googlevideo.com/videoplayback?id=VID_X&itag=137&mime=video%2Fmp4",
    contentType: "video/mp4",
    capturedAt: 30000,
  });
  const conflictAud = normalizeCapturedStream({
    tabId: 11,
    rawUrl: "https://rr1.googlevideo.com/videoplayback?id=VID_Y&itag=140&mime=audio%2Fmp4",
    contentType: "audio/mp4",
    capturedAt: 30500,
  });

  const entries = groupStreamsIntoEntries([
    vidA,
    audA,
    genVid,
    genAud,
    otherTabAud,
    conflictVid,
    conflictAud,
  ]);

  const pairs = entries.filter((e) => e.type === "pair");
  const singles = entries.filter((e) => e.type === "single");

  assert.equal(pairs.length, 2);
  assert.equal(singles.length, 3);

  const ytPair = pairs.find((p) => p.video.videoId === "VID_A");
  assert.ok(ytPair);
  assert.equal(ytPair.audio.videoId, "VID_A");
  assert.equal(ytPair.totalSize, 1500);
  assert.match(ytPair.pairId, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);

  // Deterministic pairId across repeated calls
  const entries2 = groupStreamsIntoEntries([audA, vidA]);
  assert.equal(entries2[0].pairId, ytPair.pairId);
});

test("site detection matches whole domains only (netflix.com is not x.com)", () => {
  assert.equal(isHostOrSubdomain("x.com", "x.com"), true);
  assert.equal(isHostOrSubdomain("mobile.x.com", "x.com"), true);
  assert.equal(isHostOrSubdomain("netflix.com", "x.com"), false);
  assert.equal(isHostOrSubdomain("evilinstagram.com", "instagram.com"), false);

  assert.equal(detectSite("https://cdn.example.net/v.mp4", "https://www.netflix.com/watch/1"), "generic");
  assert.equal(detectSite("https://cdn.example.net/v.mp4", "https://www.dropbox.com/s/abc"), "generic");
  assert.equal(detectSite("https://cdn.example.net/v.mp4", "https://notyoutube.com/v"), "generic");
  assert.equal(detectSite("https://video.twimg.com/a.m3u8", "https://x.com/u/status/1"), "x");
  assert.equal(detectSite("https://cdn.example.net/v.mp4", "https://www.instagram.com/reel/abc"), "instagram");
});

test("clicks inside an iframe prefer streams captured in that same frame", () => {
  const top = { type: "single", stream: { kind: "video", frameId: 0, normalizedUrl: "https://a/top.mp4" }, capturedAt: 2 };
  const embed = { type: "single", stream: { kind: "hls", frameId: 7, normalizedUrl: "https://b/embed.m3u8" }, capturedAt: 1 };
  const pair = {
    type: "pair",
    video: { kind: "video", frameId: 9 },
    audio: { kind: "audio", frameId: 9 },
    capturedAt: 3,
  };
  const all = [top, embed, pair];

  assert.deepEqual(preferEntriesFromFrame(all, 7), [embed]);
  assert.deepEqual(preferEntriesFromFrame(all, 9), [pair]);
  assert.deepEqual(preferEntriesFromFrame(all, 0), [top]);
  // Unknown frame or a frame with no captured streams keeps every candidate.
  assert.deepEqual(preferEntriesFromFrame(all, 42), all);
  assert.deepEqual(preferEntriesFromFrame(all, undefined), all);
});
