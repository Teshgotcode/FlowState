/**
 * The UI language FlowState starts in. Norwegian systems report bokmål as
 * `nb`, nynorsk as `nn` and older setups as `no`; the app ships one Norwegian
 * locale, `no`, so all three land there. Every other system starts in English
 * until the user picks a language.
 */
const NORWEGIAN_TAGS = new Set(["no", "nb", "nn"]);

const primaryTag = (tag: string) =>
  tag.trim().toLowerCase().replace(/_/g, "-").split("-")[0];

export const isNorwegianLocale = (tag: string | null | undefined): boolean =>
  !!tag && NORWEGIAN_TAGS.has(primaryTag(tag));

/** `nb-NO` and `nn` map to the shipped `no` locale; other tags pass through. */
export const normalizeUiLanguageTag = (tag: string): string =>
  isNorwegianLocale(tag) ? "no" : tag;

/** First-run UI language: Norwegian for a Norwegian system, else English. */
export const defaultUiLanguage = (
  systemLocale: string | null | undefined,
): "no" | "en" => (isNorwegianLocale(systemLocale) ? "no" : "en");

/** The two languages the onboarding toggle offers. */
export const ONBOARDING_UI_LANGUAGES = ["en", "no"] as const;
