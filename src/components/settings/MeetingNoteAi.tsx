import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  commands,
  type AgentCli,
  type AgentCliStatus,
  type LocalNoteAiStatus,
  type MeetingNoteProvider,
} from "@/bindings";
import { Radio } from "../ui/Radio";
import { SettingContainer } from "../ui/SettingContainer";
import { SettingsGroup } from "../ui/SettingsGroup";
import { Dropdown } from "../ui/Dropdown";
import { Input } from "../ui/Input";
import { TextLink } from "../ui/TextLink";
import { ApiKeyField } from "./PostProcessingSettingsApi/ApiKeyField";
import { NoteConsentDialog } from "../meeting/NoteConsentDialog";
import { useSettings } from "../../hooks/useSettings";
import { isCloudProvider, needsConsent, providerLabelKey } from "@/lib/utils/meetingNoteAi";

/** The providers in the order they appear. The two CLIs lead: the user's own
 * subscription, no API keys; then the machine itself; then NTNU's service. */
const PROVIDERS: MeetingNoteProvider[] = [
  "none",
  "claude_code",
  "codex",
  "local",
  "idun",
];

const CLI_PROVIDERS: MeetingNoteProvider[] = ["claude_code", "codex"];

/** The provider's CLI, when it is one. */
const cliOf = (provider: MeetingNoteProvider): AgentCli | null =>
  provider === "claude_code"
    ? "claude_code"
    : provider === "codex"
      ? "codex"
      : null;

/**
 * The meeting-note AI: who writes the notes (and answers "Ask") for meetings.
 * Its own setting, apart from dictation post-processing — dictation keeps
 * running wherever it was set up.
 */
export const MeetingNoteAi: React.FC = () => {
  const { t } = useTranslation();
  const { settings } = useSettings();
  const [cliStatus, setCliStatus] = useState<
    Record<AgentCli, AgentCliStatus | null>
  >({ claude_code: null, codex: null });
  const [localStatus, setLocalStatus] = useState<LocalNoteAiStatus | null>(
    null,
  );
  const [pendingConsent, setPendingConsent] =
    useState<MeetingNoteProvider | null>(null);
  const [idunModels, setIdunModels] = useState<string[] | null>(null);
  const [idunUnreachable, setIdunUnreachable] = useState(false);

  const provider = settings?.meeting_note_provider ?? "none";
  const consents = settings?.meeting_note_consents ?? [];
  const models = settings?.meeting_note_models ?? {};
  const idunKey = settings?.meeting_note_api_keys?.idun ?? "";

  // What the machine has: the CLIs and the local options. Asked once; the
  // statuses change only when something is installed or logged in elsewhere.
  useEffect(() => {
    for (const cli of ["claude_code", "codex"] as AgentCli[]) {
      void commands
        .checkMeetingNoteCli(cli)
        .then((status) =>
          setCliStatus((prev) => ({ ...prev, [cli]: status })),
        )
        .catch(() => {});
    }
    void commands
      .checkLocalMeetingNoteAi()
      .then(setLocalStatus)
      .catch(() => setLocalStatus(null));
  }, []);

  // IDUN's model list, for the picker. The key arrives masked once set; the
  // masked value is as good as a real one for asking the list, and when IDUN
  // cannot be reached the hint says why (off the NTNU network or VPN).
  useEffect(() => {
    if (provider !== "idun" || !idunKey) {
      setIdunModels(null);
      setIdunUnreachable(false);
      return;
    }
    let cancelled = false;
    commands.getIdunModels().then((result) => {
      if (cancelled) return;
      if (result.status === "ok") {
        setIdunModels(result.data.models);
        setIdunUnreachable(false);
      } else {
        setIdunModels(null);
        setIdunUnreachable(true);
      }
    });
    return () => {
      cancelled = true;
    };
  }, [provider, idunKey]);

  /** Choosing a cloud provider asks for consent first: until the user
   * agrees, no transcript can be sent to it. */
  const choose = (next: MeetingNoteProvider) => {
    if (next === provider) return;
    if (needsConsent(settings, next)) {
      setPendingConsent(next);
      return;
    }
    void commands.setMeetingNoteProvider(next);
  };

  const agreeConsent = async () => {
    const chosen = pendingConsent;
    setPendingConsent(null);
    if (!chosen) return;
    await commands.grantMeetingNoteConsent(chosen);
    await commands.setMeetingNoteProvider(chosen);
  };

  const cliStatusLabel = (cli: AgentCli): string | null => {
    const status = cliStatus[cli];
    if (!status) return null;
    if (!status.path) return t("settings.meetingNoteAi.status.notFound");
    if (status.logged_in === false) {
      return t("settings.meetingNoteAi.status.notLoggedIn");
    }
    return t("settings.meetingNoteAi.status.ready", { path: status.path });
  };

  const localStatusLabel = (): string | null => {
    if (!localStatus) return null;
    if (localStatus.model) {
      return t("settings.meetingNoteAi.status.localModel", {
        model: localStatus.model,
      });
    }
    if (localStatus.apple_intelligence) {
      return t("settings.meetingNoteAi.status.appleIntelligence");
    }
    return t("settings.meetingNoteAi.status.localNone");
  };

  const statusOf = (option: MeetingNoteProvider): string | null => {
    const cli = cliOf(option);
    return cli ? cliStatusLabel(cli) : localStatusLabel();
  };

  return (
    <SettingsGroup title={t("settings.meetingNoteAi.title")}>
      <SettingContainer
        title={t("settings.meetingNoteAi.chooserTitle")}
        description={t("settings.meetingNoteAi.description")}
        descriptionMode="tooltip"
        layout="stacked"
        grouped={true}
      >
        <div role="radiogroup" aria-label={t("settings.meetingNoteAi.title")}>
          <ProviderRow
            option="none"
            label={t(providerLabelKey("none"))}
            hint={t("settings.meetingNoteAi.hint.none")}
            selected={provider}
            status={null}
            onSelect={choose}
          />
          <p className="mt-3 mb-1 text-xs text-ink-3">
            {t("settings.meetingNoteAi.ownAgentHeading")}
          </p>
          {CLI_PROVIDERS.map((option) => (
            <ProviderRow
              key={option}
              option={option}
              label={t(providerLabelKey(option))}
              hint={t("settings.meetingNoteAi.hint.ownAgent")}
              selected={provider}
              status={cliStatusLabel(cliOf(option)!)}
              onSelect={choose}
            />
          ))}
          <ProviderRow
            option="local"
            label={t(providerLabelKey("local"))}
            hint={t("settings.meetingNoteAi.hint.local")}
            selected={provider}
            status={localStatusLabel()}
            onSelect={choose}
          />
          <ProviderRow
            option="idun"
            label={t(providerLabelKey("idun"))}
            hint={t("settings.meetingNoteAi.hint.idun")}
            selected={provider}
            status={null}
            onSelect={choose}
          />
        </div>
      </SettingContainer>

      {cliOf(provider) && (
        <SettingContainer
          title={t("settings.meetingNoteAi.cliModel.title")}
          description={t("settings.meetingNoteAi.cliModel.description")}
          descriptionMode="tooltip"
          layout="horizontal"
          grouped={true}
        >
          <ModelNameField
            value={models[provider] ?? ""}
            onCommit={(model) =>
              void commands.setMeetingNoteModel(provider, model)
            }
          />
        </SettingContainer>
      )}

      {provider === "local" && (
        <SettingContainer
          title={t("settings.meetingNoteAi.localOnly.title")}
          description={t("settings.meetingNoteAi.localOnly.description")}
          descriptionMode="tooltip"
          layout="horizontal"
          grouped={true}
        >
          <p className="text-xs text-ink-3">{localStatusLabel()}</p>
        </SettingContainer>
      )}

      {provider === "idun" && (
        <>
          <SettingContainer
            title={t("settings.meetingNoteAi.idunKey.title")}
            description={t("settings.meetingNoteAi.idunKey.description")}
            descriptionMode="tooltip"
            layout="horizontal"
            grouped={true}
          >
            <ApiKeyField
              value={idunKey}
              onBlur={(key) => void commands.setIdunApiKey(key)}
              disabled={false}
              placeholder={t("settings.meetingNoteAi.idunKey.placeholder")}
            />
          </SettingContainer>
          <SettingContainer
            title={t("settings.meetingNoteAi.idunModel.title")}
            description={t("settings.meetingNoteAi.idunModel.description")}
            descriptionMode="tooltip"
            layout="horizontal"
            grouped={true}
          >
            <div className="flex items-center gap-2">
              <Dropdown
                options={(idunModels ?? []).map((model) => ({
                  value: model,
                  label: model,
                }))}
                selectedValue={models.idun ?? null}
                onSelect={(model) =>
                  void commands.setMeetingNoteModel("idun", model)
                }
                placeholder={
                  idunModels && idunModels.length > 0
                    ? t("settings.meetingNoteAi.idunModel.placeholder", {
                        model: idunModels[0],
                      })
                    : t("settings.meetingNoteAi.idunModel.placeholderNoList")
                }
                disabled={!idunModels}
                className="min-w-[280px]"
              />
            </div>
          </SettingContainer>
          <p className="px-4 pb-2 text-xs text-ink-3">
            {idunUnreachable
              ? t("settings.meetingNoteAi.idunUnreachable")
              : t("settings.meetingNoteAi.idunNetworkNote")}
          </p>
        </>
      )}

      {isCloudProvider(provider) && consents.includes(provider) && (
        <p className="px-4 pb-2 text-xs text-ink-3">
          {t("settings.meetingNoteAi.consentGiven", {
            provider: t(providerLabelKey(provider)),
          })}{" "}
          <TextLink
            className="text-xs"
            onClick={() => void commands.revokeMeetingNoteConsent(provider)}
          >
            {t("settings.meetingNoteAi.consentRevoke")}
          </TextLink>
        </p>
      )}

      {pendingConsent && (
        <NoteConsentDialog
          provider={pendingConsent}
          onAgree={() => void agreeConsent()}
          onCancel={() => setPendingConsent(null)}
        />
      )}
    </SettingsGroup>
  );
};

interface ProviderRowProps {
  option: MeetingNoteProvider;
  label: string;
  hint: string;
  selected: MeetingNoteProvider;
  status: string | null;
  onSelect: (option: MeetingNoteProvider) => void;
}

/** One provider choice: the radio, the name, one line of what it means and,
 * when known, whether the machine can use it right now. */
const ProviderRow: React.FC<ProviderRowProps> = ({
  option,
  label,
  hint,
  selected,
  status,
  onSelect,
}) => (
  <button
    type="button"
    role="radio"
    aria-checked={selected === option}
    onClick={() => onSelect(option)}
    className="flex w-full cursor-pointer items-start gap-2.5 rounded-md px-2 py-2 text-start transition-colors hover:bg-wash"
  >
    <Radio checked={selected === option} className="mt-0.5" />
    <span className="min-w-0">
      <span className="block text-sm font-medium text-text">{label}</span>
      <span className="block text-xs text-ink-3">{hint}</span>
      {status && <span className="block text-xs text-ink-3">{status}</span>}
    </span>
  </button>
);

/** A model name the user can leave empty for the CLI's own default. */
const ModelNameField: React.FC<{
  value: string;
  onCommit: (model: string) => void;
}> = ({ value, onCommit }) => {
  const [local, setLocal] = useState(value);
  React.useEffect(() => setLocal(value), [value]);
  return (
    <Input
      value={local}
      onChange={(event) => setLocal(event.target.value)}
      onBlur={() => onCommit(local.trim())}
      variant="compact"
      className="min-w-[220px]"
    />
  );
};
