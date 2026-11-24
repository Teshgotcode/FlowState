import React, { useEffect, useState } from "react";
import { AlertTriangle, FileWarning } from "lucide-react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { listen } from "@tauri-apps/api/event";
import { emit } from "@tauri-apps/api/event";
import {
  commands,
  type HistoryEntry,
  type MeetingActionItem,
  type MeetingNoteFailure,
  type MeetingNoteProvider,
} from "@/bindings";
import { Button } from "../../ui/Button";
import { Spinner } from "../../ui/Spinner";
import { NoteConsentDialog } from "../../meeting/NoteConsentDialog";
import {
  needsConsent,
  noteMadeWithKeys,
  providerLabelKey,
} from "@/lib/utils/meetingNoteAi";
import { MeetingAskPanel } from "./MeetingAskPanel";
import { useSettings } from "../../../hooks/useSettings";

/** The message each failure reason shows. The banner under a meeting without
 * a note reuses the same copy. */
const FAILURE_MESSAGE_KEYS: Record<MeetingNoteFailure, string> = {
  not_a_meeting: "settings.history.meetingNote.failedNotMeeting",
  no_transcript: "settings.history.meetingNote.failedNoTranscript",
  no_provider: "settings.history.meetingNote.failedNoProvider",
  no_model: "settings.history.meetingNote.failedNoModel",
  no_local_llm: "settings.history.meetingNote.failedNoLocalLlm",
  already_generating: "settings.history.meetingNote.failed",
  llm_unreachable: "settings.history.meetingNote.failedUnreachable",
  invalid_response: "settings.history.meetingNote.failedInvalidResponse",
  cancelled: "settings.history.meetingNote.cancelled",
  consent_required: "settings.history.meetingNote.failedConsent",
  not_installed: "settings.history.meetingNote.failedNotInstalled",
  not_logged_in: "settings.history.meetingNote.failedNotLoggedIn",
  rate_limited: "settings.history.meetingNote.failedRateLimited",
  timed_out: "settings.history.meetingNote.failedTimedOut",
  no_api_key: "settings.history.meetingNote.failedNoApiKey",
};

interface MeetingNoteSectionProps {
  entry: HistoryEntry;
  /** Scroll the transcript to the segment starting at this timestamp; the
   * "Ask" tab's quotes click through to their place in the transcript. */
  onJumpToSegment: (t0Ms: number) => void;
}

/** The payload of the backend's note-run event. */
interface NoteRunPayload {
  entry_id: number;
  running: boolean;
}

/** The meeting note: the draft the chosen AI writes over this meeting's
 * transcript, and the "Ask" tab, where the same AI answers questions about
 * the meeting with quotes back into the transcript. The note sits above the
 * transcript, marked as a draft the user must check; a cloud AI only ever
 * sees the transcript after the user agreed to send it there. */
export const MeetingNoteSection: React.FC<MeetingNoteSectionProps> = ({
  entry,
  onJumpToSegment,
}) => {
  const { t } = useTranslation();
  const { settings } = useSettings();
  const [tab, setTab] = useState<"note" | "ask">("note");
  const [generating, setGenerating] = useState(false);
  const [autoRunning, setAutoRunning] = useState(false);
  const [pendingConsent, setPendingConsent] =
    useState<MeetingNoteProvider | null>(null);

  const note = entry.metadata?.meeting_note ?? null;
  const noteFailure = entry.metadata?.meeting_note_failure ?? null;
  const hasTranscript =
    (entry.metadata?.segments?.length ?? 0) > 0 ||
    entry.transcription_text.trim().length > 0;

  const provider = settings?.meeting_note_provider ?? "none";
  const providerLabel = t(providerLabelKey(provider));

  // The note can also be written in the background (after a meeting's
  // transcription finishes), so follow the backend's run event and the
  // one-shot answer for this entry, not just this window's own clicks.
  useEffect(() => {
    let cancelled = false;
    void commands
      .isMeetingNoteRunning(entry.id)
      .then((running) => {
        if (!cancelled) setAutoRunning(running);
      })
      .catch(() => {});
    const unlisten = listen<NoteRunPayload>("meeting-note-run", (event) => {
      if (event.payload.entry_id === entry.id) {
        setAutoRunning(event.payload.running);
      }
    });
    return () => {
      cancelled = true;
      unlisten.then((fn) => fn());
    };
  }, [entry.id]);

  const showFailure = (reason: MeetingNoteFailure, detail: string | null) => {
    if (detail) {
      // The detail is for the log, never for the user: it can quote the
      // endpoint's raw error text.
      console.warn("Meeting note generation failed:", detail);
    }
    if (reason === "cancelled") {
      toast(t("settings.history.meetingNote.cancelled"));
      return;
    }
    if (reason === "already_generating") {
      // The button is disabled while this window generates; this only happens
      // when another window started a run for the same entry.
      console.warn("A meeting note generation is already running");
      return;
    }
    // The banner on the entry says why there is no note; a toast would say
    // the same thing twice.
    if (noteFailure === reason) return;
    toast(
      t(FAILURE_MESSAGE_KEYS[reason], {
        provider: providerLabel,
      }),
    );
  };

  const runGenerate = async () => {
    setGenerating(true);
    try {
      const result = await commands.generateMeetingNote(entry.id);
      if (result.status === "ok" && result.data.outcome === "failed") {
        showFailure(result.data.reason, result.data.detail);
      }
      // A generated note arrives on the entry itself, through the history
      // update the backend emits; the transcript stays exactly as it was.
    } catch (error) {
      console.error("Failed to generate the meeting note:", error);
      toast.error(t("settings.history.meetingNote.failed"));
    } finally {
      setGenerating(false);
    }
  };

  /** The generate button, gated: a cloud AI sees the transcript only after
   * the user agreed to send it there. */
  const handleGenerate = async () => {
    if (generating || autoRunning) return;
    if (needsConsent(settings, provider)) {
      setPendingConsent(provider);
      return;
    }
    await runGenerate();
  };

  const handleConsentAgree = async () => {
    const chosen = pendingConsent;
    setPendingConsent(null);
    if (!chosen) return;
    await commands.grantMeetingNoteConsent(chosen);
    await runGenerate();
  };

  const handleCancel = async () => {
    try {
      await commands.cancelMeetingNote(entry.id);
    } catch (error) {
      console.error("Failed to cancel the meeting note generation:", error);
    }
  };

  /** The banner's shortcut out of this window: straight to the setting. */
  const openProviderSetting = () => {
    void emit("navigate-section", "general");
  };

  if (!hasTranscript) return null;

  const busy = generating || autoRunning;

  return (
    <section
      aria-label={t("settings.history.meetingNote.title")}
      className="mb-4 rounded-lg border border-line bg-wash p-3 space-y-3"
    >
      <div className="flex items-center justify-between gap-2">
        <div
          role="tablist"
          aria-label={t("settings.history.meetingNote.title")}
          className="flex items-center gap-0.5 rounded-lg border border-line-strong bg-wash p-0.5"
        >
          {(
            [
              ["note", "settings.history.meetingNote.tab"],
              ["ask", "settings.history.meetingAsk.tab"],
            ] as const
          ).map(([id, labelKey]) => (
            <button
              key={id}
              type="button"
              role="tab"
              aria-selected={tab === id}
              onClick={() => setTab(id)}
              className={`cursor-pointer rounded-md px-2 py-1 text-xs font-semibold transition-colors ${
                tab === id
                  ? "bg-logo-primary/20 text-text"
                  : "text-ink-3 hover:bg-line"
              }`}
            >
              {t(labelKey)}
            </button>
          ))}
        </div>
        {tab === "note" &&
          (busy ? (
            <div className="flex items-center gap-2">
              <Spinner />
              <span className="text-sm text-ink-3">
                {t("settings.history.meetingNote.generating")}
              </span>
              <Button variant="secondary" size="sm" onClick={handleCancel}>
                {t("settings.history.meetingNote.cancel")}
              </Button>
            </div>
          ) : (
            <Button
              variant={note ? "secondary" : "primary"}
              size="sm"
              onClick={handleGenerate}
              title={t("settings.history.meetingNote.description")}
            >
              {note
                ? t("settings.history.meetingNote.regenerate")
                : t("settings.history.meetingNote.generate")}
            </Button>
          ))}
      </div>

      {tab === "ask" ? (
        <MeetingAskPanel entry={entry} onJumpToSegment={onJumpToSegment} />
      ) : note ? (
        <div className="space-y-3">
          <p className="flex items-center gap-1.5 text-xs text-warning">
            <AlertTriangle
              className="h-3.5 w-3.5 shrink-0"
              aria-hidden="true"
            />
            {(() => {
              const madeWith = noteMadeWithKeys(note.provider, note.model);
              return madeWith
                ? t(madeWith.key, {
                    provider: t(providerLabelKey(madeWith.provider)),
                    model: note.model,
                  })
                : t("settings.history.meetingNote.draftLabel", {
                    model: note.model,
                  });
            })()}
          </p>

          <div>
            <h4 className="text-sm font-semibold">
              {t("settings.history.meetingNote.summary")}
            </h4>
            <p className="mt-0.5 text-sm break-words whitespace-pre-wrap text-text select-text">
              {note.summary}
            </p>
          </div>

          {/* Topic sections when the note has them; the fixed buckets are
              what notes written before sections existed fall back to. */}
          {(note.sections ?? []).map((section) => (
            <div key={section.heading}>
              <h4 className="text-sm font-semibold">{section.heading}</h4>
              <ul className="mt-0.5 list-disc space-y-0.5 ps-5 text-sm text-text select-text">
                {(section.bullets ?? []).map((bullet) => (
                  <li key={bullet} className="break-words">
                    {bullet}
                  </li>
                ))}
              </ul>
            </div>
          ))}
          {(note.sections ?? []).length === 0 && (
            <>
              <NoteList
                label={t("settings.history.meetingNote.decisions")}
                items={note.decisions}
              />
              <ActionItemList items={note.action_items} />
              <NoteList
                label={t("settings.history.meetingNote.openQuestions")}
                items={note.open_questions}
              />
            </>
          )}
        </div>
      ) : (
        <div className="space-y-3">
          {busy && (
            <p className="text-sm text-ink-3">
              {t("settings.history.meetingNote.generating")}
            </p>
          )}
          {!busy && noteFailure && (
            <div className="rounded-lg border border-line-strong bg-surface p-3 space-y-2">
              <p className="flex items-center gap-1.5 text-sm font-medium text-text">
                <FileWarning
                  className="h-4 w-4 shrink-0"
                  aria-hidden="true"
                />
                {t("settings.history.meetingNote.bannerTitle")}
              </p>
              <p className="text-sm text-ink-2">
                {t(FAILURE_MESSAGE_KEYS[noteFailure], {
                  provider: providerLabel,
                })}
              </p>
              <div className="flex items-center gap-2">
                <Button variant="primary" size="sm" onClick={handleGenerate}>
                  {t("settings.history.meetingNote.retry")}
                </Button>
                <Button
                  variant="secondary"
                  size="sm"
                  onClick={openProviderSetting}
                >
                  {t("settings.history.meetingNote.openSetting")}
                </Button>
              </div>
            </div>
          )}
          {!busy && !noteFailure && (
            <p className="text-sm text-ink-3">
              {t("settings.history.meetingNote.description")}
            </p>
          )}
        </div>
      )}

      {pendingConsent && (
        <NoteConsentDialog
          provider={pendingConsent}
          onAgree={() => void handleConsentAgree()}
          onCancel={() => setPendingConsent(null)}
        />
      )}
    </section>
  );
};

const noneKey = "settings.history.meetingNote.none";

/** One of the note's plain list fields; an empty list says so, plainly. */
const NoteList: React.FC<{ label: string; items: string[] }> = ({
  label,
  items,
}) => {
  const { t } = useTranslation();
  return (
    <div>
      <h4 className="text-sm font-semibold">{label}</h4>
      {items.length === 0 ? (
        <p className="mt-0.5 text-sm text-ink-3">{t(noneKey)}</p>
      ) : (
        <ul className="mt-0.5 space-y-1">
          {items.map((item, index) => (
            <li
              key={index}
              className="text-sm break-words text-text select-text"
            >
              {item}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
};

/** The action items, each with its owner on the line under the task when the
 * transcript named one. */
const ActionItemList: React.FC<{ items: MeetingActionItem[] }> = ({
  items,
}) => {
  const { t } = useTranslation();
  return (
    <div>
      <h4 className="text-sm font-semibold">
        {t("settings.history.meetingNote.actionItems")}
      </h4>
      {items.length === 0 ? (
        <p className="mt-0.5 text-sm text-ink-3">{t(noneKey)}</p>
      ) : (
        <ul className="mt-0.5 space-y-1.5">
          {items.map((item, index) => (
            <li key={index}>
              <p className="text-sm break-words text-text select-text">
                {item.task}
              </p>
              {item.owner?.trim() ? (
                <p className="text-xs text-ink-3">
                  {t("settings.history.meetingNote.responsible", {
                    owner: item.owner,
                  })}
                </p>
              ) : null}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
};
