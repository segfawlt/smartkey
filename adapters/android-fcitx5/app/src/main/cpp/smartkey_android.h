/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

#ifndef FCITX5_ANDROID_SMARTKEY_ANDROID_H
#define FCITX5_ANDROID_SMARTKEY_ANDROID_H

#include <atomic>
#include <cstdint>
#include <memory>
#include <string>
#include <string_view>
#include <unordered_map>
#include <vector>

#include <fcitx-config/configuration.h>
#include <fcitx-config/enum.h>
#include <fcitx-config/iniparser.h>
#include <fcitx-config/option.h>
#include <fcitx-config/rawconfig.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addonmanager.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputcontextproperty.h>
#include <fcitx/inputmethodengine.h>
#include <fcitx/instance.h>

#include "smartkey.h"

namespace fcitx::smartkey {

enum class ViW2UMode { NonStart, Everywhere, Disabled };
FCITX_CONFIG_ENUM_NAME(ViW2UMode,
                       "After first letter (Telex)",
                       "Everywhere",
                       "Disabled (Simple Telex)");

FCITX_CONFIGURATION(
    SmartKeyAndroidConfig,
    Option<bool> enabled{this, "Enabled", "Enable SmartKey autocorrect", true};
    Option<bool> autoCapitalizeSentence{
        this, "AutoCapitalizeSentence", "Auto-capitalize first word of sentences", true};
    Option<bool> doubleSpacePeriod{
        this, "DoubleSpacePeriod", "Double-space inserts a period", true};
    Option<bool> enableCandidateBar{
        this, "EnableCandidateBar", "Show suggestions in candidate bar", true};
    Option<int, IntConstrain> pageSize{
        this, "PageSize", "Suggestion bar limit", 5, IntConstrain(3, 8)};
    Option<bool> viModernTone{
        this, "ViModernTone", "Vietnamese modern tone placement (hoà, tuý)", true};
    Option<bool> viFreeMarking{
        this, "ViFreeMarking", "Vietnamese free tone/mark order", true};
    Option<bool> viAutoRestoreNonVn{
        this, "ViAutoRestoreNonVn", "Auto-restore non-Vietnamese words", true};
    Option<ViW2UMode> viW2U{
        this, "ViW2U", "Vietnamese w -> ư shortcut", ViW2UMode::NonStart};
    Option<bool> viBracketTransform{
        this, "ViBracketTransform", "Vietnamese [ / ] -> ơ / ư", false};
)

/**
 * Extension seam for per-language composition strategies.
 * `PackTier::Data` languages (en, es, fr, ...) use `DirectComposer`;
 * Phase 2 composed IMEs (such as Vietnamese Telex) plug in here without
 * coupling language-specific logic into `SmartKeyAndroidEngine`.
 */
class LanguageComposer {
public:
    virtual ~LanguageComposer() = default;
    [[nodiscard]] virtual std::string_view lang() const = 0;
    [[nodiscard]] virtual bool usesPreeditComposition() const = 0;
};

class DirectComposer final : public LanguageComposer {
public:
    explicit DirectComposer(std::string lang) : lang_(std::move(lang)) {}
    [[nodiscard]] std::string_view lang() const override { return lang_; }
    [[nodiscard]] bool usesPreeditComposition() const override { return false; }

private:
    std::string lang_;
};

class VietnameseTelexComposer final : public LanguageComposer {
public:
    [[nodiscard]] std::string_view lang() const override { return "vi"; }
    [[nodiscard]] bool usesPreeditComposition() const override { return true; }
};

class SmartKeyAndroidState final : public InputContextProperty {
public:
    SmartKeyAndroidState() : session_(smartkey_session_new()) {}
    ~SmartKeyAndroidState() override {
        if (session_ != nullptr) {
            SmartKeyEngineHandle *engine =
                engineCell_ ? engineCell_->load(std::memory_order_acquire) : nullptr;
            smartkey_session_free_with_engine(session_, engine);
            session_ = nullptr;
        }
    }

    SmartKeyAndroidState(const SmartKeyAndroidState &) = delete;
    SmartKeyAndroidState &operator=(const SmartKeyAndroidState &) = delete;

    void setEngineCell(std::shared_ptr<std::atomic<SmartKeyEngineHandle *>> cell) {
        engineCell_ = std::move(cell);
    }
    [[nodiscard]] SmartKeySessionHandle *session() const { return session_; }

    std::string activePreedit;
    std::string lastApp;
    std::string lastLang;
    uint8_t lastProfile = SMARTKEY_PROFILE_BYPASS;

private:
    SmartKeySessionHandle *session_ = nullptr;
    std::shared_ptr<std::atomic<SmartKeyEngineHandle *>> engineCell_;
};

class SmartKeyAndroidEngine final : public InputMethodEngineV3 {
public:
    explicit SmartKeyAndroidEngine(Instance *instance);
    ~SmartKeyAndroidEngine() override;

    SmartKeyAndroidEngine(const SmartKeyAndroidEngine &) = delete;
    SmartKeyAndroidEngine &operator=(const SmartKeyAndroidEngine &) = delete;

    void keyEvent(const InputMethodEntry &entry, KeyEvent &event) override;
    std::vector<InputMethodEntry> listInputMethods() override;

    const Configuration *getConfig() const override { return &config_; }
    void setConfig(const RawConfig &config) override;
    void reloadConfig() override;
    void save() override;

    void activate(const InputMethodEntry &entry, InputContextEvent &event) override;
    void deactivate(const InputMethodEntry &entry, InputContextEvent &event) override;
    void reset(const InputMethodEntry &entry, InputContextEvent &event) override;

    void onCandidateSelected(InputContext *ic, const std::string &word);

    static constexpr const char *ConfPath = "conf/smartkey.conf";

private:
    uint8_t classifyContextProfile(const InputContext *ic) const;
    void syncSessionContext(InputContext *ic, SmartKeyAndroidState *state,
                            const std::string &langCode);
    void updatePreeditAndCandidates(InputContext *ic, SmartKeyAndroidState *state);
    void clearPreeditUI(InputContext *ic, SmartKeyAndroidState *state);
    void commitPendingPreedit(InputContext *ic, SmartKeyAndroidState *state);
    void refreshComposers();
    void applyEngineOptions();
    void syncEnabledFromEngine();

    Instance *instance_;
    SmartKeyAndroidConfig config_;
    SmartKeyEngineHandle *engine_ = nullptr;
    std::shared_ptr<std::atomic<SmartKeyEngineHandle *>> engineCell_ =
        std::make_shared<std::atomic<SmartKeyEngineHandle *>>(nullptr);
    std::unordered_map<std::string, std::unique_ptr<LanguageComposer>> composers_;
    FactoryFor<SmartKeyAndroidState> factory_{
        [](InputContext &) { return new SmartKeyAndroidState(); }
    };
};

class SmartKeyAndroidEngineFactory final : public AddonFactory {
public:
    AddonInstance *create(AddonManager *manager) override {
        return new SmartKeyAndroidEngine(manager->instance());
    }
};

} // namespace fcitx::smartkey

#endif // FCITX5_ANDROID_SMARTKEY_ANDROID_H
