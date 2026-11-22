import assert from "node:assert/strict";
import type { Snippet } from "@/bindings";
import {
  buildDictionaryBundle,
  mergeDictionaryBundle,
  parseDictionaryBundle,
} from "./dictionaryBundle";

const snippet = (
  trigger: string,
  expansion: string,
  case_sensitive = false,
): Snippet => ({ trigger, expansion, case_sensitive });

// Export → import round trip: a second profile ends up with the same
// dictionary the first one exported.
const profileA_words = ["FlowState", "aksjekapital", "Kari Nordmann"];
const profileA_snippets = [snippet("mvh", "med vennlig hilsen")];
const bundle = buildDictionaryBundle(
  "Kullet 2025",
  profileA_words,
  profileA_snippets,
);
assert.equal(bundle.format, "flowstate-dictionary-bundle");
assert.equal(bundle.version, 1);
assert.equal(bundle.name, "Kullet 2025");
assert.ok(bundle.exported_at.length > 0, "bundle has an export date");

const raw = JSON.stringify(bundle);
const parsed = parseDictionaryBundle(raw);
assert.ok(parsed.bundle, "round-trip parses");
const merged = mergeDictionaryBundle([], [], parsed.bundle!);
assert.deepEqual(merged.words, ["FlowState", "aksjekapital", "Kari Nordmann"]);
assert.deepEqual(merged.snippets, [snippet("mvh", "med vennlig hilsen")]);
assert.equal(merged.wordsAdded, 3);
assert.equal(merged.wordsSkipped, 0);
assert.equal(merged.snippetsAdded, 1);

// Re-importing the same bundle changes nothing and reports every duplicate.
const again = mergeDictionaryBundle(
  merged.words,
  merged.snippets,
  parsed.bundle!,
);
assert.deepEqual(again.words, merged.words);
assert.deepEqual(again.snippets, merged.snippets);
assert.equal(again.wordsAdded, 0);
assert.equal(again.wordsSkipped, 3);
assert.equal(again.snippetsAdded, 0);
assert.equal(again.snippetsSkipped, 1);

// Duplicates inside the bundle itself are double-checked too.
const selfDup = mergeDictionaryBundle([], [], {
  ...parsed.bundle!,
  dictionary: ["omsetning", "Omsetning"],
  snippets: [
    snippet("mvh", "med vennlig hilsen"),
    snippet("MVH", "med vennlig hilsen"),
  ],
});
assert.deepEqual(selfDup.words, ["omsetning"]);
assert.equal(selfDup.wordsAdded, 1);
assert.equal(selfDup.wordsSkipped, 1);
assert.deepEqual(selfDup.snippets, [snippet("mvh", "med vennlig hilsen")]);
assert.equal(selfDup.snippetsSkipped, 1);

// A conflicting snippet trigger is skipped, kept as the user wrote it, and
// reported instead of overwritten.
const conflict = mergeDictionaryBundle(
  ["aksjekapital"],
  [snippet("mvh", "min egen utvidelse")],
  {
    ...parsed.bundle!,
    dictionary: ["aksjekapital"],
    snippets: [snippet("MVH", "noe annet")],
  },
);
assert.deepEqual(conflict.snippets, [snippet("mvh", "min egen utvidelse")]);
assert.deepEqual(conflict.conflicts, ["MVH"]);
assert.equal(conflict.snippetsAdded, 0);
assert.equal(conflict.conflicts.length, 1);

// Bad files fail cleanly, never throw.
assert.deepEqual(parseDictionaryBundle("not json").error, {
  kind: "invalidJson",
});
assert.deepEqual(parseDictionaryBundle('{"a":1}').error, { kind: "notBundle" });
assert.deepEqual(
  parseDictionaryBundle('{"format":"flowstate-dictionary-bundle"}').error,
  { kind: "unsupportedVersion", version: 0 },
);
assert.deepEqual(
  parseDictionaryBundle(
    '{"format":"flowstate-dictionary-bundle","version":99,"dictionary":[]}',
  ).error,
  { kind: "unsupportedVersion", version: 99 },
);
assert.deepEqual(
  parseDictionaryBundle(
    '{"format":"flowstate-dictionary-bundle","version":1,"dictionary":[]}',
  ).error,
  { kind: "empty" },
);

// Malformed entries are tolerated; the valid ones still import.
const partial = parseDictionaryBundle(
  JSON.stringify({
    format: "flowstate-dictionary-bundle",
    version: 1,
    dictionary: ["budsjett", 42, "  "],
    snippets: [
      { trigger: "mvh", expansion: "Med vennlig hilsen" },
      { bad: 1 },
    ],
  }),
);
assert.ok(partial.bundle);
assert.deepEqual(partial.bundle.dictionary, ["budsjett"]);
assert.equal(partial.bundle.snippets.length, 1);

console.log("dictionaryBundle: all assertions passed");
