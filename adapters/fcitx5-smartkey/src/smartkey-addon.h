/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

#ifndef FCITX5_SMARTKEY_ADDON_H
#define FCITX5_SMARTKEY_ADDON_H

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <memory>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include <fcitx-utils/event.h>
#include <fcitx-utils/handlertable.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addoninstance.h>
#include <fcitx/addonmanager.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputcontextproperty.h>
#include <fcitx/instance.h>

#include "lotus_bridge.h"
#include "smartkey.h"
#include "smartkey_config.h"
#include "trace_logger.h"

namespace fcitx::smartkey {

using EngineCell = std::shared_ptr<std::atomic<SmartKeyEngineHandle *>>;

class SmartKeyState final : public InputContextProperty {
public:
    SmartKeyState();
    ~SmartKeyState() override;

    SmartKeyState(const SmartKeyState &) = delete;
    SmartKeyState &operator=(const SmartKeyState &) = delete;

    void setEngineCell(EngineCell cell) { engineCell_ = std::move(cell); }
    SmartKeySessionHandle *session() const { return session_; }
    uint32_t icId() const { return icId_; }

    void armLotusBurst(uint64_t nowMs) { lotus_.armBurst(nowMs); }
    void rearmLotusBurstEcho(uint64_t nowMs) { lotus_.rearmBurstEcho(nowMs); }
    void clearLotusBurst() { lotus_.clearBurst(); }
    bool isInLotusBurst(uint64_t nowMs) const { return lotus_.isInBurst(nowMs); }
    bool expectsLotusEchoBackspace(uint64_t nowMs) const {
        return lotus_.expectsEchoBackspace(nowMs);
    }
    void noteLotusUserBackspace(uint64_t nowMs) { lotus_.noteUserBackspace(nowMs); }
    void clearLotusUserBackspace() { lotus_.clearUserBackspace(); }
    bool takeLotusLateEchoSuspect(uint64_t nowMs) {
        return lotus_.takeLateEchoSuspect(nowMs);
    }

    void setSuppressPostKey(bool v) { lotus_.setSuppressPost(v); }
    bool takeSuppressPostKey() { return lotus_.takeSuppressPost(); }

    void setPendingBoundary(uint32_t cp) { lotus_.setBoundary(cp); }
    bool hasPendingBoundary() const { return lotus_.hasPendingBoundary; }
    uint32_t pendingBoundaryCp() const { return lotus_.boundaryCp(); }
    uint32_t takePendingBoundary() { return lotus_.takeBoundary(); }
    void clearPendingBoundary() { lotus_.clearBoundary(); }

    void markLotusActivity() {
        lotus_.markActivity();
        surroundingSync_.markClientMutated();
    }
    bool hasLotusActivityInWord() const { return lotus_.hasActivityInWord(); }
    bool takeLotusActivityInWord() { return lotus_.takeActivityInWord(); }

    void pushPostBoundaryChar(uint32_t cp) { lotus_.pushPostBoundaryChar(cp); }
    std::size_t postBoundaryQueueLen() const {
        return lotus_.pendingPostBoundaryChars.size();
    }
    std::vector<uint32_t> takePostBoundaryChars() {
        return lotus_.takePostBoundaryChars();
    }

    void appendVkBoundaryCommit(std::string_view s) {
        lotus_.appendVkBoundaryCommit(s);
    }
    const std::string &vkBoundaryCommit() const {
        return lotus_.vkBoundaryCommit();
    }
    std::string takeVkBoundaryCommit() {
        return lotus_.takeVkBoundaryCommit();
    }

    bool isSelfCommitting() const { return lotus_.selfCommitting; }
    void setSelfCommitting(bool v) { lotus_.selfCommitting = v; }

    void resetLotusTracking() { lotus_.reset(); }

    void noteForwardedLotusChar(uint64_t nowMs) {
        lotusPacer_.noteForwardedChar(nowMs);
    }
    void clearLastForwardedLotusChar() {
        lotusPacer_.clearLastForwardedChar();
    }
    bool shouldPaceLotusPress(uint64_t nowMs, bool isCharOrBoundary) const {
        return lotusPacer_.shouldPacePress(nowMs, isCharOrBoundary);
    }
    void enqueuePacedKey(const Key &rawKey, int time) {
        lotusPacer_.enqueue(rawKey, time);
    }
    bool interceptPacedRelease(const Key &rawKey, int time) {
        return lotusPacer_.interceptRelease(rawKey, time);
    }
    bool hasPacedKeys() const { return lotusPacer_.hasQueued(); }
    bool isPacedQueueFull() const { return lotusPacer_.isFull(); }
    bool popPacedKey(LotusSameBatchPacer::QueuedKey &out) {
        return lotusPacer_.popFront(out);
    }
    void setPacedKeyTimer(std::unique_ptr<EventSourceTime> timer) {
        lotusPacer_.setTimer(std::move(timer));
    }
    void cancelPacedKeys() { lotusPacer_.cancelAll(); }
    bool isReplayingPacedKey() const { return lotusPacer_.replaying; }
    void setReplayingPacedKey(bool v) { lotusPacer_.replaying = v; }

    void markClientMutated() { surroundingSync_.markClientMutated(); }
    void markSurroundingUpdated() { surroundingSync_.markSurroundingUpdated(); }
    void resetSurroundingSync() {
        surroundingSync_.reset();
        surroundDedup_.reset();
    }
    void resetSurroundingTrust() {
        surroundingSync_.resetTrust();
        surroundDedup_.reset();
    }
    bool isSurroundingSynced() const {
        return surroundingSync_.surroundingSynced;
    }
    bool isSurroundingUntrusted() const {
        return surroundingSync_.surroundingUntrusted;
    }
    void checkUnansweredBeforeDelete(bool fallbackAvailable) {
        surroundingSync_.checkUnansweredBeforeDelete(fallbackAvailable);
    }
    void armSurroundingDeleteCheck(std::string_view preText,
                                   uint32_t preCursorChars,
                                   uint32_t deleteChars,
                                   std::string_view insertedUtf8) {
        surroundingSync_.armDeleteCheck(preText, preCursorChars, deleteChars,
                                        insertedUtf8);
    }
    DeleteCheckVerdict verifyPendingSurroundingDelete(std::string_view text,
                                                      uint32_t cursorChars,
                                                      uint32_t anchorChars) {
        return surroundingSync_.verifyPendingDelete(text, cursorChars,
                                                    anchorChars);
    }
    bool shouldEmitSurroundTrace(uint32_t c, uint32_t a, bool sy,
                                 std::string_view sl) {
        return surroundDedup_.shouldEmit(c, a, sy, sl);
    }
    bool canUseDeleteSurrounding(bool hasSurroundingCap,
                                 bool isSurroundingValid, uint32_t cursor,
                                 uint32_t deleteChars,
                                 std::string_view frontend) const {
        return surroundingSync_.canUseDeleteSurrounding(
            hasSurroundingCap, isSurroundingValid, cursor, deleteChars,
            frontend);
    }

    void setPendingDelayedCommit(std::string text,
                                 std::unique_ptr<EventSourceTime> timer) {
        cancelPendingDelayedCommit();
        pendingDelayedCommit_ = std::move(text);
        delayedCommitTimer_ = std::move(timer);
    }
    bool hasPendingDelayedCommit() const {
        return !pendingDelayedCommit_.empty();
    }
    std::string takePendingDelayedCommit() {
        auto timer = std::move(delayedCommitTimer_);
        if (timer) {
            timer->setEnabled(false);
        }
        std::string out = std::move(pendingDelayedCommit_);
        pendingDelayedCommit_.clear();
        return out;
    }
    void cancelPendingDelayedCommit() {
        auto timer = std::move(delayedCommitTimer_);
        if (timer) {
            timer->setEnabled(false);
        }
        pendingDelayedCommit_.clear();
    }

    static constexpr uint64_t kSelfReplaceResetGuardMs =
        SelfReplaceResetGuard::kGuardMs;

    void markSelfReplace(uint64_t nowMs) {
        selfReplaceGuard_.markSelfReplace(nowMs);
    }
    void clearSelfReplaceGuard() { selfReplaceGuard_.clear(); }
    bool shouldIgnoreClientReset(uint64_t nowMs) const {
        return selfReplaceGuard_.shouldIgnoreClientReset(
            isSelfCommitting(), hasPendingDelayedCommit(), nowMs);
    }

    bool shouldLogProfileTransition(uint8_t profile, std::string_view reason) {
        if (lastLoggedProfile_ == profile && lastLoggedReason_ == reason) {
            return false;
        }
        lastLoggedProfile_ = profile;
        lastLoggedReason_ = std::string(reason);
        return true;
    }

private:
    SmartKeySessionHandle *session_ = nullptr;
    EngineCell engineCell_{};
    uint32_t icId_ = 0;
    LotusBridgeTracker lotus_{};
    LotusSameBatchPacer lotusPacer_{};
    SurroundingSyncTracker surroundingSync_{};
    SurroundingTraceDedup surroundDedup_{};
    SelfReplaceResetGuard selfReplaceGuard_{};
    std::string pendingDelayedCommit_;
    std::unique_ptr<EventSourceTime> delayedCommitTimer_;
    uint8_t lastLoggedProfile_ = 0xFF;
    std::string lastLoggedReason_;
};

class SmartKeyAddon final : public AddonInstance {
public:
    explicit SmartKeyAddon(Instance *instance);
    ~SmartKeyAddon() override;

    const Configuration *getConfig() const override;
    void setConfig(const RawConfig &config) override;
    void reloadConfig() override;
    void save() override;

private:
    void onKeyEvent(KeyEvent &keyEvent);
    void onPostKeyEvent(KeyEvent &keyEvent);
    void onCommitString(CommitStringEvent &commitEvent);
    void onUpdatePreedit(Event &event);
    void onSurroundingTextUpdated(Event &event);
    void focusOutContext(InputContext *ic);
    void onInputContextReset(InputContext *ic);
    void onSwitchInputMethod(InputContext *ic);
    void resetContext(InputContext *ic, bool forLangSwitch = false);
    bool isInputMethodSwitchKey(const Key &key) const;
    std::string resolveDirectKeyboardLang(InputContext *ic) const;
    bool isLotusActive(InputContext *ic) const;
    uint8_t classifyProfile(InputContext *ic, std::string_view appName,
                            const char **outReason = nullptr) const;
    bool isTraceActive();
    bool canTraceContext(InputContext *ic, std::string_view appName);
    void flushPendingDelayedCommit(InputContext *ic, SmartKeyState *state);
    void scheduleNextPacedKey(InputContext *ic, SmartKeyState *state);
    void replayNextPacedKey(InputContext *ic, SmartKeyState *state);
    void disarmSessionJustAutocorrected(SmartKeyState *state, uint64_t nowMs);
    void applyDeleteAndCommit(InputContext *ic, SmartKeyState *state,
                              const SmartKeyAction &act);
    void applyReplaceAction(InputContext *ic, SmartKeyState *state,
                            KeyEvent &keyEvent,
                            const SmartKeyAction &act);
    void showToggleTip(bool enabled, bool ok);
    void showSaveErrorTip();
    void syncConfigFromEngine() const;

    Instance *instance_ = nullptr;
    SmartKeyEngineHandle *engine_ = nullptr;
    EngineCell engineCell_{};
    mutable SmartKeyConfig config_{};
    FactoryFor<SmartKeyState> factory_;
    TraceLogger trace_{};
    std::vector<std::unique_ptr<HandlerTableEntry<EventHandler>>> eventWatchers_;
};

class SmartKeyAddonFactory final : public AddonFactory {
public:
    AddonInstance *create(AddonManager *manager) override {
        return new SmartKeyAddon(manager->instance());
    }
};

} // namespace fcitx::smartkey

#endif // FCITX5_SMARTKEY_ADDON_H
