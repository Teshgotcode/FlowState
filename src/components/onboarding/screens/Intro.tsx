import React, { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { HardDrive, Heart, Languages, Keyboard } from "lucide-react";
import FlowStateLogo from "../../icons/FlowStateLogo";
import FlowStateMark from "../../icons/FlowStateMark";
import { OnboardingShell } from "../OnboardingShell";
import { UiLanguageToggle } from "../UiLanguageToggle";
import { useSettings } from "@/hooks/useSettings";
import { getSupportedLanguage } from "@/i18n";
import { prefersReducedMotion } from "@/lib/utils/motion";
import "./intro.css";

interface IntroProps {
  progress: { index: number; count: number };
  onContinue: () => void;
  preview?: boolean;
}

/* The orb: five pill bars on a 96 grid, breathing around y = 48. Heights
   follow the brand glyph, tallest in the centre; the centre bar is ember. */
const ORB_BARS = [30, 46, 62, 46, 30].map((h, i) => ({
  x: 15.2 + i * 14.8,
  y: 48 - h / 2,
  h,
}));
/* Bar 2 (0-based) is ember; it dissolves into the mark's ink as it lands. */
const EMBER_BAR = 2;

/* Where each bar goes when the orb resolves into the FlowState mark: the
   two survivors land exactly on the mark's bars (24-grid geometry x 4), the
   rest sink away. Transform-origin is each bar's own centre (fill-box), so
   translate is the distance between the two centres. */
const MORPH = [
  { transform: "translate(10.4px, 4px) scale(1.5, 0.12)", opacity: 0 },
  { transform: "translate(-4.4px, 4px) scale(1.6, 0.12)", opacity: 0 },
  { transform: "translate(-19.2px, 4px) scale(2.8, 0.8)", opacity: 0 },
  { transform: "translate(3.6px, 13.6px) scale(1.6, 0.12)", opacity: 0 },
  { transform: "translate(-11.2px, 13.6px) scale(2.8, 1.0133)", opacity: 0 },
];
/* Survivors stay under the real mark while it crossfades in on top, so
   their opacity hands off later than the sinking bars'. */
const SURVIVORS = new Set([2, 4]);

/* Every bar breathes once and is back at rest at the same instant; the
   morph takes over right there, so the handoff never snaps. */
const BREATH_END_MS = 1600;
const BAR_DELAYS = [0, 120, 240, 360, 480];
const DICTATE_MS = 260; // after the bars settle, the sample line starts
const WORD_MS = 110;

/**
 * Screen 0: the promise, before any setting is touched. Three claims, each of
 * which the app actually keeps: nothing leaves the machine, it works in every
 * app, and it speaks both languages from the first launch. The English | Norsk
 * toggle sits above them, so the rest of onboarding reads in the right one.
 * Above it all, a small film: the orb resolves into the wordmark while a
 * sample line dictates itself into a chip, the way a real take types.
 */
export const Intro: React.FC<IntroProps> = ({
  progress,
  onContinue,
  preview = false,
}) => {
  const { t, i18n } = useTranslation();
  const { updateSetting } = useSettings();
  const uiLanguage = getSupportedLanguage(i18n.language) || "en";

  const reduced = useMemo(prefersReducedMotion, []);
  const [settled, setSettled] = useState(reduced);
  const [typed, setTyped] = useState(0);

  const changeUiLanguage = (code: string) => {
    i18n.changeLanguage(code);
    if (!preview) updateSetting("app_language", code);
  };

  const sample = t("onboarding.intro.sample");
  const words = sample.split(" ");
  const shown = reduced ? words : words.slice(0, typed);
  const typing = shown.length > 0 && shown.length < words.length;

  // The orb resolves once, after one shared breath.
  useEffect(() => {
    if (reduced || settled) return;
    const timer = setTimeout(() => setSettled(true), BREATH_END_MS);
    return () => clearTimeout(timer);
  }, [reduced, settled]);

  // The sample line dictates itself in word by word, and again in the other
  // language the moment the toggle flips it.
  useEffect(() => {
    if (reduced || !settled) return;
    setTyped(0);
    const timers = words.map((_, i) =>
      setTimeout(() => setTyped(i + 1), DICTATE_MS + i * WORD_MS),
    );
    return () => timers.forEach(clearTimeout);
    // words.length covers sample; sample is the dep that matters.
  }, [reduced, settled, sample]);

  const promises = [
    {
      icon: HardDrive,
      title: t("onboarding.intro.localTitle"),
      body: t("onboarding.intro.localBody"),
    },
    {
      icon: Keyboard,
      title: t("onboarding.intro.anywhereTitle"),
      body: t("onboarding.intro.anywhereBody"),
    },
    {
      icon: Languages,
      title: t("onboarding.intro.languageTitle"),
      body: t("onboarding.intro.languageBody"),
    },
  ];

  return (
    <OnboardingShell
      progress={progress}
      backdrop={
        <div className="intro-aurora">
          <i />
          <i />
          <i />
        </div>
      }
      left={
        <p className="intro-credit">
          {t("onboarding.intro.credit")}
          <Heart
            size={11}
            strokeWidth={0}
            aria-hidden="true"
            className="intro-heart fill-[var(--flow-ember)] text-[var(--flow-ember)]"
          />
        </p>
      }
      primary={
        // The house primary is pastel; on this near-white screen it reads as
        // disabled, so the one action on the page is solid ink.
        <button
          type="button"
          onClick={onContinue}
          className="h-[38px] cursor-pointer rounded-[9px] border border-text bg-text px-[18px] text-[13px] font-[600] text-surface transition-opacity hover:opacity-90 focus-visible:ring-2 focus-visible:ring-logo-primary"
        >
          {t("onboarding.intro.cta")}
        </button>
      }
    >
      <div className="flex h-full flex-col justify-center ps-[28px] pe-[28px] pb-[4px]">
        {/* The language choice comes before any copy is read: the whole app,
            this screen included, switches the moment it is picked. */}
        <div className="intro-in mb-[18px]" style={{ animationDelay: "120ms" }}>
          <UiLanguageToggle value={uiLanguage} onChange={changeUiLanguage} />
        </div>

        {/* The hero: the orb resolves into the mark and wordmark. */}
        <div
          className="intro-hero mb-[10px]"
          data-phase={settled ? "settled" : "orb"}
        >
          {!reduced && (
            <>
              <span className="intro-glow" aria-hidden="true" />
              <svg className="intro-orb" viewBox="0 0 96 96" aria-hidden="true">
                {ORB_BARS.map((bar, i) => (
                  <rect
                    key={i}
                    x={bar.x}
                    y={bar.y}
                    width={8}
                    height={bar.h}
                    rx={4}
                    className="intro-bar"
                    data-ember={i === EMBER_BAR || undefined}
                    style={
                      settled
                        ? {
                            transform: MORPH[i].transform,
                            opacity: MORPH[i].opacity,
                            // Order matches the transition list in intro.css:
                            // transform, opacity, fill.
                            transitionDelay: SURVIVORS.has(i)
                              ? "0ms, 240ms, 0ms"
                              : "0ms, 40ms, 0ms",
                            // The ember bar takes the mark's ink as it lands.
                            fill:
                              i === EMBER_BAR ? "currentColor" : undefined,
                          }
                        : ({
                            "--bar-dur": `${BREATH_END_MS - BAR_DELAYS[i]}ms`,
                            "--bar-delay": `${BAR_DELAYS[i]}ms`,
                          } as React.CSSProperties)
                    }
                  />
                ))}
              </svg>
            </>
          )}
          {settled && (
            <div className="intro-brand">
              <FlowStateMark
                width={40}
                height={40}
                eyesOnMount
                className="mb-[3px] text-text"
              />
              <FlowStateLogo width={104} className="mb-[4px] block" />
            </div>
          )}
        </div>

        <h1
          className="intro-in m-0 max-w-[19ch] font-display text-[34px] font-semibold leading-[40px] tracking-[-0.02em] text-text"
          style={{ animationDelay: "200ms" }}
        >
          {t("onboarding.intro.title")}
        </h1>
        <p
          className="intro-in mt-[8px] max-w-[46ch] text-[14.5px] leading-[23px] text-ink-2"
          style={{ animationDelay: "260ms" }}
        >
          {t("onboarding.intro.subtitle")}
        </p>

        {/* A one-line proof: the line arrives by voice, word by word. */}
        <div
          className="intro-chip intro-in mt-[16px]"
          data-typing={typing || undefined}
          style={{ animationDelay: "340ms" }}
        >
          <span className="intro-chip-wave" aria-hidden="true">
            <i />
            <i />
            <i />
            <i />
            <i />
          </span>
          <p className="intro-chip-text">
            {shown.map((word, i) => (
              <React.Fragment key={i}>
                <span className="intro-word">{word}</span>{" "}
              </React.Fragment>
            ))}
            <span className="intro-caret" aria-hidden="true" />
          </p>
        </div>

        <ul className="mt-[18px] flex flex-col gap-[12px]">
          {promises.map(({ icon: Icon, title, body }, i) => (
            <li
              key={title}
              className="intro-in flex items-start gap-[11px]"
              style={{ animationDelay: `${420 + i * 70}ms` }}
            >
              <span className="mt-[1px] flex h-[30px] w-[30px] shrink-0 items-center justify-center rounded-[8px] border border-line bg-surface-soft text-ink-2">
                <Icon size={16} strokeWidth={1.9} />
              </span>
              <div className="min-w-0">
                <p className="text-[13px] font-[600] leading-[19px] text-text">
                  {title}
                </p>
                <p className="text-[12.5px] leading-[19px] text-ink-2">
                  {body}
                </p>
              </div>
            </li>
          ))}
        </ul>
      </div>
    </OnboardingShell>
  );
};
