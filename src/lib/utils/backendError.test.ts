import assert from "node:assert/strict";
import type { TFunction } from "i18next";
import { backendErrorDetail, backendErrorKey } from "./backendError";

const t = ((key: string) => `t:${key}`) as unknown as TFunction;

// Known failures map to a locale key, whatever detail follows them.
assert.equal(
  backendErrorKey("no shared folder selected"),
  "errors.backend.noSyncFolder",
);
assert.equal(
  backendErrorKey("folder is not writable: Permission denied (os error 13)"),
  "errors.backend.folderNotWritable",
);
assert.equal(
  backendErrorKey(
    "bundle seal does not match the manifest; it is damaged or tampered with",
  ),
  "errors.backend.bundleDamaged",
);
assert.equal(
  backendErrorKey(
    "Failed to update VAD backend: Cannot change the VAD backend while recording",
  ),
  "errors.backend.busyRecording",
);

// A known error is localized in every UI language.
assert.equal(
  backendErrorDetail("sync is off", t, "no"),
  "t:errors.backend.syncOff",
);
assert.equal(
  backendErrorDetail("sync is off", t, "en"),
  "t:errors.backend.syncOff",
);

// An unknown one is shown raw only to an English UI; elsewhere the caller's
// localized headline stands alone instead of an English sentence.
assert.equal(
  backendErrorDetail("whisper context exploded", t, "en"),
  "whisper context exploded",
);
assert.equal(
  backendErrorDetail("whisper context exploded", t, "no"),
  undefined,
);
assert.equal(backendErrorDetail(new Error("boom"), t, "en"), "boom");
assert.equal(backendErrorDetail("", t, "en"), undefined);

console.log("backendError: all assertions passed");
