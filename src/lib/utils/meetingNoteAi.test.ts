// Self-check for the meeting-note AI helpers: which providers are cloud, when
// consent is still missing, and which label a saved note carries.
import assert from "node:assert/strict";
import {
  isCloudProvider,
  needsConsent,
  noteMadeWithKeys,
  NOTE_FAILURE_MESSAGE_KEYS,
  providerLabelKey,
} from "./meetingNoteAi";

assert.equal(isCloudProvider("claude_code"), true);
assert.equal(isCloudProvider("codex"), true);
assert.equal(isCloudProvider("idun"), true);
assert.equal(isCloudProvider("local"), false);
assert.equal(isCloudProvider("none"), false);

const withConsent = (given: string[]) =>
  ({ meeting_note_consents: given } as Parameters<
    typeof needsConsent
  >[0]);

// Every cloud choice needs its own stored consent; local and none never do.
assert.equal(needsConsent(withConsent([]), "claude_code"), true);
assert.equal(needsConsent(withConsent(["claude_code"]), "codex"), true);
assert.equal(needsConsent(withConsent(["claude_code"]), "claude_code"), false);
assert.equal(needsConsent(withConsent([]), "local"), false);
assert.equal(needsConsent(withConsent([]), "none"), false);
assert.equal(needsConsent(null, "claude_code"), true);

// The label under a note names the maker, with the model only when it has one.
assert.equal(noteMadeWithKeys(null, "m"), null);
assert.deepEqual(noteMadeWithKeys("claude_code", ""), {
  key: "settings.history.meetingNote.madeWith",
  provider: "claude_code",
});
assert.deepEqual(noteMadeWithKeys("idun", "glm-4.7"), {
  key: "settings.history.meetingNote.madeWithModel",
  provider: "idun",
});

assert.equal(
  providerLabelKey("local"),
  "settings.meetingNoteAi.provider.local",
);

// Every failure reason has copy, so no banner ever renders a raw reason.
for (const [reason, key] of Object.entries(NOTE_FAILURE_MESSAGE_KEYS)) {
  assert.ok(key.startsWith("settings.history.meetingNote."), reason);
  assert.ok(!key.includes("undefined"), reason);
}
assert.equal(
  NOTE_FAILURE_MESSAGE_KEYS.no_provider,
  "settings.history.meetingNote.failedNoProvider",
);

console.log("meetingNoteAi tests passed");
