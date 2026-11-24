import React from "react";
import { useTranslation } from "react-i18next";
import { type MeetingNoteProvider } from "@/bindings";
import { Button } from "../ui/Button";
import { Dialog } from "../ui/Dialog";
import { providerLabelKey } from "@/lib/utils/meetingNoteAi";

interface NoteConsentDialogProps {
  /** The cloud provider the transcript would go to. */
  provider: MeetingNoteProvider;
  /** The user agreed: store the consent and go on. */
  onAgree: () => void;
  /** Any other way out (Escape, X, backdrop) sends nothing. */
  onCancel: () => void;
}

/** The blocking gate before a meeting transcript is sent to a third party
 * (Claude Code, Codex, NTNU IDUN): nothing leaves the machine until the
 * user agrees, and the agreement is stored so they are asked once. */
export const NoteConsentDialog: React.FC<NoteConsentDialogProps> = ({
  provider,
  onAgree,
  onCancel,
}) => {
  const { t } = useTranslation();
  return (
    <Dialog
      open={true}
      onOpenChange={(open) => {
        if (!open) onCancel();
      }}
      title={t("meeting.noteConsent.title", {
        provider: t(providerLabelKey(provider)),
      })}
      closeLabel={t("common.close")}
      footer={
        <>
          <Button variant="secondary" size="sm" onClick={onCancel}>
            {t("meeting.noteConsent.cancel")}
          </Button>
          <Button variant="primary" size="sm" onClick={onAgree}>
            {t("meeting.noteConsent.agree")}
          </Button>
        </>
      }
    >
      <p className="text-sm text-text">
        {t("meeting.noteConsent.body", {
          provider: t(providerLabelKey(provider)),
        })}
      </p>
    </Dialog>
  );
};
