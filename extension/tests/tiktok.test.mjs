import test from "node:test";
import assert from "node:assert/strict";

import { normalizeCapturedStream, tiktokFileKey } from "../lib/sites.js";
import { groupStreamsIntoEntries } from "../lib/pairing.js";
import { matchTikTokEntry } from "../lib/tiktok_match.js";

// Real URL shapes seen on tiktok.com/foryou (signatures shortened).
const CURRENT_KEY = "oIIUnfIA4dAFHEPz4XjekAfPCzDwDC4EODKWsB";
const NEXT_KEY = "oYA7HQu2E1AjBE3RX2PBaIBzEiYTciQIQV4o2";
const cdn = (key, sig = "a4fb757949c61985c04dbe77f9223146") =>
  `https://v16-webapp.tiktok.com/${sig}/6b2a7700/video/tos/alisg/tos-alisg-pve-0037c001/${key}/?a=1988&bt=383&mime_type=video_mp4&rc=x`;

function captured(key, { capturedAt, size, pageUrl = "https://www.tiktok.com/foryou" }) {
  return normalizeCapturedStream({
    tabId: 1,
    rawUrl: cdn(key),
    contentType: "video/mp4",
    contentRangeTotal: size,
    pageUrl,
    pageTitle: "TikTok",
    capturedAt,
  });
}

test("tiktokFileKey reads the CDN file segment and ignores other URLs", () => {
  assert.equal(tiktokFileKey(cdn(CURRENT_KEY)), CURRENT_KEY);
  assert.equal(
    tiktokFileKey(
      `https://v16-webapp-prime.tiktok.com/video/tos/alisg/tos-alisg-pve-0037c001/${NEXT_KEY}/?a=1988`,
    ),
    NEXT_KEY,
  );
  assert.equal(tiktokFileKey("https://www.tiktok.com/aweme/v1/play/?item_id=1"), null);
  assert.equal(tiktokFileKey("https://example.com/video.mp4"), null);
});

test("TikTok streams are identified by their own file, never by the page URL", () => {
  // The address bar still shows the current video while the next one preloads.
  const preloadedNext = captured(NEXT_KEY, {
    capturedAt: 2000,
    size: 3_000_000,
    pageUrl: "https://www.tiktok.com/@someone/video/7710302429585214740",
  });
  assert.equal(preloadedNext.site, "tiktok");
  assert.equal(preloadedNext.videoId, `tt_file_${NEXT_KEY}`);
});

test("clicking the playing video downloads it, not the preloaded next one", () => {
  // Current video started first; the next one was preloaded later and is bigger,
  // which is exactly what used to win the old timestamp/size guess.
  const streams = [
    captured(CURRENT_KEY, { capturedAt: 1000, size: 1_200_000 }),
    captured(NEXT_KEY, { capturedAt: 1500, size: 3_000_000 }),
  ];
  const entries = groupStreamsIntoEntries(streams, { proximityMs: 5000 });

  const clickedFiles = [
    { url: cdn("owAAcLQfoDMWNSA4nwLdWQBM8SgTgYQifogfee"), height: 1024 },
    { url: cdn(CURRENT_KEY), height: 1280 },
    { url: "https://www.tiktok.com/aweme/v1/play/?item_id=7710302429585214740", height: 1280 },
  ];
  const res = matchTikTokEntry(entries, clickedFiles, "7710302429585214740");
  assert.equal(res.matchedBy, "tiktok_file_key");
  assert.equal(tiktokFileKey(res.entry.stream.rawUrl), CURRENT_KEY);

  // And clicking the next video picks the next video.
  const next = matchTikTokEntry(entries, [{ url: cdn(NEXT_KEY), height: 1080 }], "7705105031317540116");
  assert.equal(tiktokFileKey(next.entry.stream.rawUrl), NEXT_KEY);
});

test("prefers the highest quality of the clicked video when several were captured", () => {
  const LOW = "aaaaaaaaaaaaaaaaaaaaLOW540";
  const HIGH = "bbbbbbbbbbbbbbbbbbbHIGH1080";
  const entries = groupStreamsIntoEntries(
    [captured(LOW, { capturedAt: 1000, size: 900_000 }), captured(HIGH, { capturedAt: 900, size: 2_500_000 })],
    { proximityMs: 5000 },
  );
  const res = matchTikTokEntry(
    entries,
    [
      { url: cdn(LOW), height: 540 },
      { url: cdn(HIGH), height: 1080 },
    ],
    "1",
  );
  assert.equal(tiktokFileKey(res.entry.stream.rawUrl), HIGH);
});

test("known video with nothing captured yet: refuse instead of grabbing a neighbour", () => {
  const entries = groupStreamsIntoEntries([captured(NEXT_KEY, { capturedAt: 1500, size: 3_000_000 })], {
    proximityMs: 5000,
  });
  const res = matchTikTokEntry(entries, [{ url: cdn(CURRENT_KEY), height: 1280 }], "7710302429585214740");
  assert.deepEqual(res, { entry: null, matchedBy: "tiktok_not_captured" });
});

test("no TikTok hints: leaves the decision to the other strategies", () => {
  assert.equal(matchTikTokEntry([], [], null), null);
  assert.equal(matchTikTokEntry([], undefined, undefined), null);
});
