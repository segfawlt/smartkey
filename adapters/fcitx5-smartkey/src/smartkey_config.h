/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

#ifndef FCITX5_SMARTKEY_CONFIG_H
#define FCITX5_SMARTKEY_CONFIG_H

#include <fcitx-config/configuration.h>
#include <fcitx-config/enum.h>
#include <fcitx-config/iniparser.h>
#include <fcitx-config/option.h>
#include <fcitx-config/rawconfig.h>

namespace fcitx::smartkey {

FCITX_CONFIGURATION(
    SmartKeyIniConfig,
    KeyListOption toggleKey{this, "ToggleKey",
                            "Toggle SmartKey Autocorrect",
                            {}, KeyListConstrain()};)

enum class AggressivenessOption { Conservative, Balanced, Aggressive };
FCITX_CONFIG_ENUM_NAME(AggressivenessOption, "Careful", "Balanced", "Eager")

enum class DialectOption { Mixed, EnUs, EnGb };
FCITX_CONFIG_ENUM_NAME(DialectOption, "US + UK (Mixed)", "US English",
                       "UK English")

enum class UndoModeOption { Step, Immediate, Off };
FCITX_CONFIG_ENUM_NAME(UndoModeOption, "Stepwise", "Instant", "Off")

enum class UnknownAppPolicyOption { Default, Bypass, Browser, Chat, Prose };
FCITX_CONFIG_ENUM_NAME(UnknownAppPolicyOption, "Built-in", "Off (Bypass)",
                       "Browser", "Chat", "Prose")

enum class LogLevelOption { Interesting, All };
FCITX_CONFIG_ENUM_NAME(LogLevelOption, "Important only", "Every word")

enum class LearningModeOption { Full, FixesOnly, Off };
FCITX_CONFIG_ENUM_NAME(LearningModeOption, "Full", "Fixes only", "Off")

enum class PassiveScopeOption { Everywhere, SkipBrowsers, ProseOnly };
FCITX_CONFIG_ENUM_NAME(PassiveScopeOption, "Everywhere", "Skip browsers",
                       "Prose only")

FCITX_CONFIGURATION(
    SmartKeyCorrectionConfig,
    OptionWithAnnotation<AggressivenessOption, ToolTipAnnotation> strength{
        this,
        "Strength",
        "Correction strength",
        AggressivenessOption::Balanced,
        {},
        {},
        ToolTipAnnotation(
            "How sure SmartKey must be before it changes a word. Careful fixes "
            "fewer words but almost never guesses wrong; Eager fixes more.")};
    OptionWithAnnotation<DialectOption, ToolTipAnnotation> spelling{
        this,
        "Spelling",
        "Spelling dialect",
        DialectOption::Mixed,
        {},
        {},
        ToolTipAnnotation(
            "US + UK leaves both colour and color alone. US English or UK "
            "English also rewrites valid words into that spelling.")};
    OptionWithAnnotation<bool, ToolTipAnnotation> fixMissedSpaces{
        this,
        "FixMissedSpaces",
        "Fix missed spaces",
        true,
        {},
        {},
        ToolTipAnnotation(
            "Splits run-together words such as \"ofthe\" into \"of the\" when "
            "both halves are common words.")};
    OptionWithAnnotation<bool, ToolTipAnnotation> addApostrophes{
        this,
        "AddApostrophes",
        "Add apostrophes",
        true,
        {},
        {},
        ToolTipAnnotation(
            "Turns dont into don't, doesnt into doesn't, and similar "
            "contractions.")};
    OptionWithAnnotation<bool, ToolTipAnnotation> fixShiftSlips{
        this,
        "FixShiftSlips",
        "Fix Shift slips",
        true,
        {},
        {},
        ToolTipAnnotation(
            "Repairs capitals from holding Shift a beat too long, such as "
            "THe -> The.")};
    OptionWithAnnotation<bool, ToolTipAnnotation> capitaliseNames{
        this,
        "CapitaliseNames",
        "Capitalise names",
        true,
        {},
        {},
        ToolTipAnnotation(
            "Capitalises known names and places from the language pack.")};
    OptionWithAnnotation<bool, ToolTipAnnotation> expandShorthand{
        this,
        "ExpandShorthand",
        "Expand shorthand",
        true,
        {},
        {},
        ToolTipAnnotation(
            "Expands common shorthand listed in the language pack.")};
    OptionWithAnnotation<bool, ToolTipAnnotation> capitaliseI{
        this,
        "CapitaliseI",
        "Capitalise \"i\"",
        true,
        {},
        {},
        ToolTipAnnotation("Changes a lone i into I.")};
    OptionWithAnnotation<bool, ToolTipAnnotation> capitaliseSentences{
        this,
        "CapitaliseSentences",
        "Capitalise sentences",
        false,
        {},
        {},
        ToolTipAnnotation(
            "Capitalises the first word after a full stop, question mark, or "
            "exclamation mark.")};)

FCITX_CONFIGURATION(
    SmartKeyUndoConfig,
    OptionWithAnnotation<UndoModeOption, ToolTipAnnotation> backspaceUndo{
        this,
        "BackspaceUndo",
        "Backspace undo",
        UndoModeOption::Step,
        {},
        {},
        ToolTipAnnotation(
            "Stepwise: first Backspace removes the space, second restores "
            "what you typed. Instant: one Backspace restores it. Off: "
            "Backspace only deletes.")};
    Option<int, IntConstrain, DefaultMarshaller<int>, ToolTipAnnotation>
        undoWindowMs{
            this,
            "UndoWindowMs",
            "Undo window (ms)",
            5000,
            IntConstrain(100, 60000),
            {},
            ToolTipAnnotation(
                "How long after a fix Backspace can still restore what you "
                "typed (100-60000 ms).")};)

FCITX_CONFIGURATION(
    SmartKeyVietnameseConfig,
    OptionWithAnnotation<bool, ToolTipAnnotation> viLotus{
        this,
        "ViLotus",
        "Work with fcitx5-lotus",
        true,
        {},
        {},
        ToolTipAnnotation(
            "Lets SmartKey run alongside the fcitx5-lotus Vietnamese input "
            "method and repair Telex typos.")};)

FCITX_CONFIGURATION(
    SmartKeyAppsConfig,
    OptionWithAnnotation<UnknownAppPolicyOption, ToolTipAnnotation> unlistedApps{
        this,
        "UnlistedApps",
        "Unlisted apps",
        UnknownAppPolicyOption::Default,
        {},
        {},
        ToolTipAnnotation(
            "How to treat apps not in the built-in lists or your per-app "
            "rules in rules.toml. Built-in treats them as prose.")};)

FCITX_CONFIGURATION(
    SmartKeyDiagnosticsConfig,
    OptionWithAnnotation<bool, ToolTipAnnotation> activityLog{
        this,
        "ActivityLog",
        "Activity log",
        true,
        {},
        {},
        ToolTipAnnotation(
            "Records fixes, undos, and missed words for the Activity log.")};
    OptionWithAnnotation<LogLevelOption, ToolTipAnnotation> logDetail{
        this,
        "LogDetail",
        "Log detail",
        LogLevelOption::Interesting,
        {},
        {},
        ToolTipAnnotation(
            "Every word also records words left unchanged. Useful for "
            "debugging, but the log grows quickly.")};
    Option<int, IntConstrain, DefaultMarshaller<int>, ToolTipAnnotation>
        keepLogsDays{
            this,
            "KeepLogsDays",
            "Keep logs (days)",
            14,
            IntConstrain(0, 3650),
            {},
            ToolTipAnnotation(
                "Days of activity log to keep on disk (0-3650).")};
    Option<int, IntConstrain, DefaultMarshaller<int>, ToolTipAnnotation>
        nearMissRangePct{
            this,
            "NearMissRangePct",
            "Near-miss range (%)",
            50,
            IntConstrain(0, 100),
            {},
            ToolTipAnnotation(
                "How close a skipped word must come to the fix threshold to be "
                "logged as a missed word (0-100%).")};
    OptionWithAnnotation<bool, ToolTipAnnotation> keyTrace{
        this,
        "KeyTrace",
        "Key trace",
        false,
        {},
        {},
        ToolTipAnnotation(
            "Records raw key events for bug reports. Leave off unless you are "
            "debugging.")};
    OptionWithAnnotation<bool, ToolTipAnnotation> annotateRules{
        this,
        "AnnotateRules",
        "Comment learned rules",
        true,
        {},
        {},
        ToolTipAnnotation(
            "Writes a comment next to each learned rule in rules.toml saying "
            "where it came from.")};)

FCITX_CONFIGURATION(
    SmartKeyLearningConfig,
    OptionWithAnnotation<LearningModeOption, ToolTipAnnotation> learningMode{
        this,
        "LearningMode",
        "Learning mode",
        LearningModeOption::Full,
        {},
        {},
        ToolTipAnnotation(
            "Full learns fixes, blocks, and repeated new words. Fixes only "
            "stops saving passive unknown words. Off keeps shields in memory "
            "only.")};
    OptionWithAnnotation<PassiveScopeOption, ToolTipAnnotation>
        unknownWordsScope{
            this,
            "UnknownWordsScope",
            "Learn new words in",
            PassiveScopeOption::SkipBrowsers,
            {},
            {},
            ToolTipAnnotation(
                "Where repeated untouched unknown words can graduate into your "
                "personal dictionary.")};
    Option<int, IntConstrain, DefaultMarshaller<int>, ToolTipAnnotation>
        fixThreshold{
            this,
            "FixThreshold",
            "Fixes before learning",
            2,
            IntConstrain(1, 5),
            {},
            ToolTipAnnotation(
                "How many deliberate manual fixes are needed before SmartKey "
                "saves a rule (1-5).")};
    Option<int, IntConstrain, DefaultMarshaller<int>, ToolTipAnnotation>
        unknownThreshold{
            this,
            "UnknownThreshold",
            "Uses before saving word",
            3,
            IntConstrain(0, 10),
            {},
            ToolTipAnnotation(
                "How many untouched uses add an unknown word to your personal "
                "dictionary (0 = off).")};
    Option<int, IntConstrain, DefaultMarshaller<int>, ToolTipAnnotation>
        blockThreshold{
            this,
            "BlockThreshold",
            "Undos before blocking",
            1,
            IntConstrain(1, 5),
            {},
            ToolTipAnnotation(
                "How many confirmed Backspace undos are needed before "
                "permanently blocking a guess (1-5).")};
    Option<int, IntConstrain, DefaultMarshaller<int>, ToolTipAnnotation>
        stagedTtlDays{
            this,
            "StagedTtlDays",
            "Forget pending counts (days)",
            14,
            IntConstrain(0, 365),
            {},
            ToolTipAnnotation(
                "Days before unfinished learning counts expire (0 = never).")};)

FCITX_CONFIGURATION(
    SmartKeyConfig,
    OptionWithAnnotation<bool, ToolTipAnnotation> enabled{
        this,
        "Enabled",
        "Enable SmartKey autocorrect",
        true,
        {},
        {},
        ToolTipAnnotation(
            "Master switch for autocorrect across all apps (stored in "
            "rules.toml).")};
    KeyListOption toggleKey{this, "ToggleKey",
                            "Toggle SmartKey Autocorrect",
                            {}, KeyListConstrain()};
    Option<SmartKeyCorrectionConfig> correction{this, "Correction",
                                                "Correction"};
    Option<SmartKeyUndoConfig> undo{this, "Undo", "Undo"};
    Option<SmartKeyLearningConfig> learning{this, "Learning", "Learning"};
    Option<SmartKeyVietnameseConfig> vietnamese{this, "Vietnamese",
                                                "Vietnamese"};
    Option<SmartKeyAppsConfig> apps{this, "Apps", "Apps"};
    Option<SmartKeyDiagnosticsConfig> diagnostics{this, "Diagnostics",
                                                  "Diagnostics"};)

} // namespace fcitx::smartkey

#endif // FCITX5_SMARTKEY_CONFIG_H
