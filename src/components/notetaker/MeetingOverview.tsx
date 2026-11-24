import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { FileWarning, Sparkles } from "lucide-react";
import { emit, listen } from "@tauri-apps/api/event";
import {
  commands,
  type HistoryEntry,
  type MeetingNote,
  type MeetingNoteFailure,
  type MeetingNoteProvider,
} from "@/bindings";
import { Button } from "@/components/ui/Button";
import { Spinner } from "@/components/ui/Spinner";
import { NoteConsentDialog } from "@/components/meeting/NoteConsentDialog";
import { useSettings } from "@/hooks/useSettings";
import {
  needsConsent,
  noteMadeWithKeys,
  NOTE_FAILURE_MESSAGE_KEYS,
  providerLabelKey,
} from "@/lib/utils/meetingNoteAi";

interface MeetingOverviewProps {
  entry: HistoryEntry;
  /** Called after a note was generated, so the list can reload the entry. */
  onGenerated: () => void;
}

/** The payload of the backend's note-run event. */
interface NoteRunPayload {
  entry_id: number;
  running: boolean;
}

/**
 * The meeting's overview: the note the chosen AI wrote over the transcript,
 * in the shape the reference uses — one lead paragraph, then headed topic
 * sections with the concrete points as bullets, then any tasks and open
 * questions. The transcript itself is a different pane; it never stands in
 * for the overview.
 */
export const MeetingOverview: React.FC<MeetingOverviewProps> = ({
  entry,
  onGenerated,
}) => {
  const { t } = useTranslation();
  const { settings } = useSettings();
  const [generating, setGenerating] = useState(false);
  const [autoRunning, setAutoRunning] = useState(false);
  const [pendingConsent, setPendingConsent] =
    useState<MeetingNoteProvider | null>(null);

  const note = entry.metadata?.meeting_note ?? null;
  const storedFailure = entry.metadata?.meeting_note_failure ?? null;
  const provider = settings?.meeting_note_provider ?? "none";
  const providerLabel = t(providerLabelKey(provider));
  const busy = generating || autoRunning;

  // The note is also written in the background (after the meeting's
  // transcription finishes), so follow the backend's run for this entry.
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
    if (reason === "cancelled" || reason === "already_generating") {
      // A cancel is the user's own doing; a second run only happens when
      // another window started one. The banner stays out of it.
      return;
    }
    // The banner on the entry says why there is no note; a toast would say
    // the same thing twice.
    if (storedFailure === reason) return;
    toast(t(NOTE_FAILURE_MESSAGE_KEYS[reason], { provider: providerLabel }));
  };

  const runGenerate = async () => {
    setGenerating(true);
    try {
      const result = await commands.generateMeetingNote(entry.id);
      if (result.status !== "ok") return;
      if (result.data.outcome === "generated") {
        onGenerated();
        return;
      }
      // A failed run records its reason on the entry; the history update
      // brings it here for the banner.
      showFailure(result.data.reason, result.data.detail);
    } catch (error) {
      console.error("Failed to generate the meeting note:", error);
      toast.error(t("notetaker.noteFailed"));
    } finally {
      setGenerating(false);
    }
  };

  const handleGenerate = () => {
    if (busy) return;
    if (needsConsent(settings, provider)) {
      setPendingConsent(provider);
      return;
    }
    void runGenerate();
  };

  const agreeConsent = async () => {
    const chosen = pendingConsent;
    setPendingConsent(null);
    if (!chosen) return;
    await commands.grantMeetingNoteConsent(chosen);
    await runGenerate();
  };

  const openProviderSetting = () => {
    void emit("navigate-section", "general");
  };

  if (!note) {
    // Why there is no note yet: a recorded failure, or nothing chosen at
    // all. Without either, the plain offer to write one.
    const bannerFailure: MeetingNoteFailure | null =
      storedFailure ?? (provider === "none" ? "no_provider" : null);
    return (
      <div className="mt-[8px]">
        {busy ? (
          <p className="flex items-center gap-[6px] text-[12.5px] text-ink-3">
            <Spinner />
            {t("settings.history.meetingNote.generating")}
          </p>
        ) : bannerFailure ? (
          <div className="space-y-2 rounded-lg border border-line-strong bg-surface p-3">
            <p className="flex items-center gap-1.5 text-[12.5px] font-[550] text-text">
              <FileWarning
                className="h-4 w-4 shrink-0"
                aria-hidden="true"
              />
              {t("settings.history.meetingNote.bannerTitle")}
            </p>
            <p className="text-[12.5px] leading-[19px] text-ink-2">
              {t(NOTE_FAILURE_MESSAGE_KEYS[bannerFailure], {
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
        ) : (
          <>
            <p className="text-[12.5px] leading-[21px] text-ink-3">
              {t("notetaker.noNote")}
            </p>
            <button
              type="button"
              onClick={handleGenerate}
              disabled={generating}
              className="mt-[10px] flex h-[30px] cursor-pointer items-center gap-[6px] rounded-[7px] border border-line bg-surface px-[10px] text-[12.5px] font-[550] text-text transition-colors hover:bg-wash disabled:cursor-default disabled:opacity-50"
            >
              {generating ? <Spinner /> : <Sparkles size={13} />}
              {t("notetaker.makeNote")}
            </button>
          </>
        )}
        {pendingConsent && (
          <NoteConsentDialog
            provider={pendingConsent}
            onAgree={() => void agreeConsent()}
            onCancel={() => setPendingConsent(null)}
          />
        )}
      </div>
    );
  }

  return <NoteBody note={note} />;
};

/** The strings a note field holds, with the gaps a partial answer leaves out. */
const textList = (values?: (string | undefined)[]): string[] =>
  (values ?? []).filter((value): value is string => Boolean(value && value.trim()));

/** The note itself, in reading order: lead, topics, tasks, open questions. */
const NoteBody: React.FC<{ note: MeetingNote }> = ({ note }) => {
  const { t } = useTranslation();
  // Notes written before topic sections existed fall back to the fixed
  // buckets, so an old meeting still reads as an overview.
  const ownSections = note.sections ?? [];
  const sections: { heading: string; bullets: string[] }[] =
    ownSections.length > 0
      ? ownSections.map((section) => ({
          heading: section.heading ?? "",
          bullets: (section.bullets ?? []).filter(
            (bullet): bullet is string => typeof bullet === "string",
          ),
        }))
      : [
          {
            heading: t("notetaker.noteDecisions"),
            bullets: textList(note.decisions),
          },
          {
            heading: t("notetaker.noteActions"),
            bullets: (note.action_items ?? [])
              .map((item) =>
                item.task
                  ? item.owner
                    ? `${item.task} (${item.owner})`
                    : item.task
                  : "",
              )
              .filter(Boolean),
          },
          {
            heading: t("notetaker.noteQuestions"),
            bullets: textList(note.open_questions),
          },
        ].filter((section) => section.bullets.length > 0);

  return (
    <div className="mt-[8px] max-h-[46vh] overflow-y-auto pe-[4px]">
      {(() => {
        const madeWith = noteMadeWithKeys(note.provider, note.model);
        return madeWith ? (
          <p className="mb-[6px] text-[11px] text-ink-3">
            {t(madeWith.key, {
              provider: t(providerLabelKey(madeWith.provider)),
              model: note.model,
            })}
          </p>
        ) : null;
      })()}
      {note.summary && (
        <p className="text-[12.5px] leading-[21px] text-text/90">
          {note.summary}
        </p>
      )}
      {sections.map((section) => (
        <section key={section.heading} className="mt-[14px]">
          <h3 className="text-[11px] font-[600] tracking-[-0.005em] text-ink-3">
            {section.heading}
          </h3>
          <ul className="mt-[6px] flex flex-col gap-[4px]">
            {section.bullets.map((bullet) => (
              <li
                key={bullet}
                className="flex gap-[7px] text-[12.5px] leading-[20px] text-text/85"
              >
                <span aria-hidden="true" className="mt-[8px] h-[3px] w-[3px] shrink-0 rounded-full bg-ink-3" />
                <span>{bullet}</span>
              </li>
            ))}
          </ul>
        </section>
      ))}
    </div>
  );
};
