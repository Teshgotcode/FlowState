import React from "react";
import { useTranslation } from "react-i18next";
import { Dropdown } from "../ui/Dropdown";
import { SettingContainer } from "../ui/SettingContainer";
import {
  SUPPORTED_LANGUAGES,
  getSupportedLanguage,
  type SupportedLanguageCode,
} from "../../i18n";
import { useSettings } from "@/hooks/useSettings";
import { cjkSubsetFont } from "@/lib/utils/cjkFont";
import { languageName } from "@/lib/constants/languages";

interface AppLanguageSelectorProps {
  descriptionMode?: "inline" | "tooltip";
  grouped?: boolean;
}

export const AppLanguageSelector: React.FC<AppLanguageSelectorProps> =
  React.memo(({ descriptionMode = "tooltip", grouped = false }) => {
    const { t, i18n } = useTranslation();
    const { settings, updateSetting } = useSettings();

    const currentLanguage = (getSupportedLanguage(settings?.app_language) ||
      i18n.language) as SupportedLanguageCode;

    // Endonym first, then the name in the current UI language ("Deutsch
    // (tysk)" in Norwegian); a language shown in itself needs no gloss.
    const languageOptions = SUPPORTED_LANGUAGES.map((lang) => {
      const gloss = languageName(lang.code, i18n.language);
      return {
        value: lang.code,
        label: (
          <>
            <span lang={lang.code} className={cjkSubsetFont(lang.nativeName)}>
              {lang.nativeName}
            </span>
            {gloss.toLocaleLowerCase() !==
              lang.nativeName.toLocaleLowerCase() && ` (${gloss})`}
          </>
        ),
      };
    });

    const handleLanguageChange = (langCode: string) => {
      i18n.changeLanguage(langCode);
      updateSetting("app_language", langCode);
    };

    return (
      <SettingContainer
        title={t("appLanguage.title")}
        description={t("appLanguage.description")}
        descriptionMode={descriptionMode}
        grouped={grouped}
      >
        <Dropdown
          options={languageOptions}
          selectedValue={currentLanguage}
          onSelect={handleLanguageChange}
        />
      </SettingContainer>
    );
  });

AppLanguageSelector.displayName = "AppLanguageSelector";
