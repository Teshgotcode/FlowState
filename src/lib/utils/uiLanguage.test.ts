import assert from "node:assert/strict";
import {
  defaultUiLanguage,
  isNorwegianLocale,
  normalizeUiLanguageTag,
} from "./uiLanguage";

for (const tag of ["nb-NO", "nb_NO", "nn-NO", "no", "NB", "nb-Latn-NO"]) {
  assert.equal(isNorwegianLocale(tag), true, tag);
  assert.equal(defaultUiLanguage(tag), "no", tag);
  assert.equal(normalizeUiLanguageTag(tag), "no", tag);
}

for (const tag of ["en-US", "sv-SE", "da", "de-DE", "", null, undefined]) {
  assert.equal(defaultUiLanguage(tag), "en", String(tag));
}

// Other languages keep their own tag; only Norwegian variants fold into `no`.
assert.equal(normalizeUiLanguageTag("sv-SE"), "sv-SE");
assert.equal(normalizeUiLanguageTag("zh-Hant-TW"), "zh-Hant-TW");

console.log("uiLanguage: all assertions passed");
