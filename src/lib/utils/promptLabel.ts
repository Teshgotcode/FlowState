import type { TFunction } from "i18next";
import type { LLMPrompt } from "@/bindings";

/** The name each built-in prompt ships with (`settings/builtin_prompts.rs`).
 * A stored built-in that still carries it was never renamed, so it shows in
 * the UI language; a renamed one, and every prompt the user made, shows the
 * user's own name. */
const BUILT_IN_NAMES: Record<string, string> = {
  default_improve_transcriptions: "Improve Transcriptions",
  flowstate_rydd_notatet: "Clean up note",
  flowstate_mote_punkter: "Meeting notes",
  style_neutral: "Neutral",
  style_formal: "Formal",
  style_short: "Short",
  style_email: "Email",
  style_note: "Note",
  style_code_comment: "Code comment",
};

export const promptLabel = (
  prompt: Pick<LLMPrompt, "id" | "name">,
  t: TFunction,
): string => {
  const isBuiltIn = Object.prototype.hasOwnProperty.call(
    BUILT_IN_NAMES,
    prompt.id,
  );
  if (!isBuiltIn || BUILT_IN_NAMES[prompt.id] !== prompt.name) {
    return prompt.name;
  }
  return prompt.id.startsWith("style_")
    ? t(`style.presets.${prompt.id}.name`)
    : t(`transforms.builtIn.${prompt.id}`);
};
