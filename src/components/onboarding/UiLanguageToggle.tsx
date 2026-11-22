import React, { useRef } from "react";
import { useTranslation } from "react-i18next";
import { LANGUAGE_METADATA } from "@/i18n/languages";
import { ONBOARDING_UI_LANGUAGES } from "@/lib/utils/uiLanguage";

interface UiLanguageToggleProps {
  /** The UI language right now. */
  value: string;
  onChange: (code: string) => void;
}

/**
 * English | Norsk, the first choice in onboarding. Each option is written in
 * its own language, so a student who cannot read the current one still finds
 * theirs. Every other locale stays one click away under Settings.
 */
export const UiLanguageToggle: React.FC<UiLanguageToggleProps> = ({
  value,
  onChange,
}) => {
  const { t } = useTranslation();
  const refs = useRef<(HTMLButtonElement | null)[]>([]);
  // A locale other than these two (picked in Settings) leaves no radio
  // checked; the first one then takes the tab stop.
  const focusable = (ONBOARDING_UI_LANGUAGES as readonly string[]).includes(
    value,
  )
    ? value
    : ONBOARDING_UI_LANGUAGES[0];

  // Radio-group keys: arrows move and select, as a native radio set does.
  const onKeyDown = (e: React.KeyboardEvent, index: number) => {
    const step =
      e.key === "ArrowRight" || e.key === "ArrowDown"
        ? 1
        : e.key === "ArrowLeft" || e.key === "ArrowUp"
          ? -1
          : 0;
    if (!step) return;
    e.preventDefault();
    const n = ONBOARDING_UI_LANGUAGES.length;
    const next = (index + step + n) % n;
    refs.current[next]?.focus();
    onChange(ONBOARDING_UI_LANGUAGES[next]);
  };

  return (
    <div className="flex items-center gap-[10px]">
      <span
        id="ui-language-toggle-label"
        className="text-[12.5px] font-[600] text-ink-2"
      >
        {t("onboarding.intro.languagePicker")}
      </span>
      <div
        role="radiogroup"
        aria-labelledby="ui-language-toggle-label"
        className="inline-flex rounded-[10px] border border-line bg-surface-soft p-[3px]"
      >
        {ONBOARDING_UI_LANGUAGES.map((code, index) => {
          const selected = value === code;
          return (
            <button
              key={code}
              ref={(el) => {
                refs.current[index] = el;
              }}
              type="button"
              role="radio"
              aria-checked={selected}
              tabIndex={code === focusable ? 0 : -1}
              lang={code}
              data-ui-language={code}
              onClick={() => !selected && onChange(code)}
              onKeyDown={(e) => onKeyDown(e, index)}
              className={`h-[30px] cursor-pointer rounded-[7px] px-[14px] text-[13px] font-[600] transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-logo-primary ${
                selected
                  ? "bg-text text-surface"
                  : "text-ink-2 hover:bg-wash hover:text-text"
              }`}
            >
              {LANGUAGE_METADATA[code].nativeName}
            </button>
          );
        })}
      </div>
    </div>
  );
};
