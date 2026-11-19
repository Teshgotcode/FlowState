import React from "react";
import { useTranslation } from "react-i18next";
import { useSettings } from "../../hooks/useSettings";
import { ToggleSwitch } from "../ui/ToggleSwitch";

/**
 * A meeting that recorded a call stops by itself once the call app has let
 * go of the microphone and both tracks have been quiet for a minute. The
 * call app is read from CoreAudio's process list (macOS 14.2+); a
 * recording that never saw one, such as a lecture, never stops by itself.
 */
export const MeetingAutoStopSetting: React.FC = () => {
  const { t } = useTranslation();
  const { getSetting, updateSetting } = useSettings();
  const enabled = getSetting("meeting_auto_stop") ?? true;

  return (
    <ToggleSwitch
      checked={enabled}
      onChange={async (checked) => {
        try {
          await updateSetting("meeting_auto_stop", checked);
        } catch (error) {
          console.error("Failed to update the meeting auto-stop:", error);
        }
      }}
      label={t("settings.meeting.autoStopTitle")}
      description={t("settings.meeting.autoStopDescription")}
      descriptionMode="inline"
      grouped={true}
    />
  );
};
