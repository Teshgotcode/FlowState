import type { TFunction } from "i18next";

/**
 * Rust commands fail with English, developer-facing strings. Shown raw, they
 * break a Norwegian UI mid-sentence. Each failure the user can cause and fix
 * maps to a locale key here; anything else is technical detail that only
 * belongs on screen when the UI is English anyway (the log keeps it always).
 */
const KNOWN: { pattern: RegExp; key: string }[] = [
  {
    pattern: /^no shared folder selected/i,
    key: "errors.backend.noSyncFolder",
  },
  { pattern: /^sync is off/i, key: "errors.backend.syncOff" },
  { pattern: /^folder does not exist/i, key: "errors.backend.folderMissing" },
  { pattern: /^not a folder/i, key: "errors.backend.notAFolder" },
  {
    pattern: /^folder is not writable/i,
    key: "errors.backend.folderNotWritable",
  },
  {
    pattern: /^Failed to open the shared folder/i,
    key: "errors.backend.folderNotReadable",
  },
  {
    pattern: /^this is not a FlowState bundle/i,
    key: "errors.backend.notABundle",
  },
  {
    pattern: /^bundle was made by a newer FlowState/i,
    key: "errors.backend.bundleTooNew",
  },
  {
    pattern:
      /seal does not match|does not match its checksum|bundle is missing|unsafe path|manifest is unreadable|^(opening|reading) bundle/i,
    key: "errors.backend.bundleDamaged",
  },
  { pattern: /while recording/i, key: "errors.backend.busyRecording" },
  {
    pattern: /^Only a meeting has speakers/i,
    key: "errors.backend.notAMeeting",
  },
  {
    pattern: /no usable recording file|Failed to load the meeting's audio/i,
    key: "errors.backend.audioMissing",
  },
  { pattern: /^App cannot be empty/i, key: "errors.backend.appRequired" },
  {
    pattern: /No space left on device|disk full/i,
    key: "errors.backend.diskFull",
  },
  {
    pattern: /permission denied|operation not permitted/i,
    key: "errors.backend.permissionDenied",
  },
  {
    pattern:
      /error sending request|connection (refused|reset)|timed out|dns error|network|failed to connect/i,
    key: "errors.backend.network",
  },
];

/** The localized key for a known backend error, or null. */
export const backendErrorKey = (raw: string): string | null =>
  KNOWN.find(({ pattern }) => pattern.test(raw))?.key ?? null;

/**
 * Text to show for a backend error: the localized message when it is a known
 * one, the raw text in an English UI, and nothing otherwise, so the caller's
 * own localized headline stands alone.
 */
export const backendErrorDetail = (
  raw: unknown,
  t: TFunction,
  language: string,
): string | undefined => {
  const text = raw instanceof Error ? raw.message : String(raw ?? "");
  if (!text.trim()) return undefined;
  const key = backendErrorKey(text);
  if (key) return t(key);
  return language.startsWith("en") ? text : undefined;
};

/** Like `backendErrorDetail`, but never empty: inline error text needs a line. */
export const backendErrorMessage = (
  raw: unknown,
  t: TFunction,
  language: string,
): string => backendErrorDetail(raw, t, language) ?? t("errors.generic");
