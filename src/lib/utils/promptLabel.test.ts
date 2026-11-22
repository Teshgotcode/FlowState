import assert from "node:assert/strict";
import type { TFunction } from "i18next";
import { promptSummary } from "./promptLabel";

const t = ((key: string) => `t:${key}`) as unknown as TFunction;
const shipped = [
  { id: "flowstate_mote_punkter", prompt: "<transcript>…The above is…" },
  { id: "style_formal", prompt: "<transcript>…Rewrite it as formal…" },
];

// An untouched built-in is described in the UI language, not by its English
// LLM instruction.
assert.equal(
  promptSummary(shipped[0], shipped, t),
  "t:transforms.builtInDescription.flowstate_mote_punkter",
);
assert.equal(
  promptSummary(shipped[1], shipped, t),
  "t:style.presets.style_formal.description",
);

// An edited built-in and a user's own prompt show their own text.
assert.equal(
  promptSummary({ id: "style_formal", prompt: "Skriv formelt." }, shipped, t),
  "Skriv formelt.",
);
assert.equal(
  promptSummary({ id: "prompt_1", prompt: "Mine regler" }, shipped, t),
  "Mine regler",
);
// Before the defaults have loaded nothing can be called untouched.
assert.equal(promptSummary(shipped[0], undefined, t), shipped[0].prompt);

console.log("promptLabel: all assertions passed");
