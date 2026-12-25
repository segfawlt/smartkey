/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

#ifndef FCITX5_SMARTKEY_LOTUS_BRIDGE_H
#define FCITX5_SMARTKEY_LOTUS_BRIDGE_H

#include <algorithm>
#include <cctype>
#include <cstddef>
#include <cstdint>
#include <initializer_list>
#include <memory>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include <fcitx-utils/capabilityflags.h>
#include <fcitx-utils/event.h>
#include <fcitx-utils/key.h>

#include "smartkey.h"
#include "surrounding_sync.h"

namespace fcitx::smartkey {

using ::smartkey::common::DeleteCheckVerdict;
using ::smartkey::common::isWaylandFrontend;
using ::smartkey::common::SurroundingSyncTracker;

inline std::string normalizeProgramId(std::string_view raw) {
    while (!raw.empty() &&
           (raw.front() == ' ' || raw.front() == '\t' ||
            raw.front() == '\r' || raw.front() == '\n')) {
        raw.remove_prefix(1);
    }
    while (!raw.empty() &&
           (raw.back() == ' ' || raw.back() == '\t' ||
            raw.back() == '\r' || raw.back() == '\n')) {
        raw.remove_suffix(1);
    }
    if (const auto slash = raw.find_last_of("/\\");
        slash != std::string_view::npos) {
        raw.remove_prefix(slash + 1);
    }
    std::string lower(raw);
    std::transform(lower.begin(), lower.end(), lower.begin(),
                   [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
    if (lower.size() > 4 && lower.ends_with(".exe")) {
        lower.resize(lower.size() - 4);
    }
    return lower;
}

/// Extracts and normalizes the primary language subtag for `keyboard-*` IMs.
/// Returns `""` for non-keyboard IMs, empty language codes (e.g. `keyboard-brai`),
/// or `"vi"` (`keyboard-vn*`, which is not `fcitx5-lotus` Telex mode).
inline std::string normalizeKeyboardLangCode(std::string_view imName,
                                             std::string_view rawLangCode) {
    if (!imName.starts_with("keyboard-")) {
        return {};
    }
    const std::size_t sep = rawLangCode.find_first_of("_-");
    const std::string_view primary = rawLangCode.substr(0, sep);
    if (primary.empty()) {
        return {};
    }
    std::string lang;
    lang.reserve(primary.size());
    for (const char ch : primary) {
        if (ch >= 'A' && ch <= 'Z') {
            lang.push_back(static_cast<char>(ch - 'A' + 'a'));
        } else {
            lang.push_back(ch);
        }
    }
    if (lang == "vi") {
        return {};
    }
    return lang;
}

inline bool matchesExactOrAppSegment(
    std::string_view prog,
    std::initializer_list<std::string_view> names) {
    for (const auto name : names) {
        if (prog == name) {
            return true;
        }
    }
    if (prog.find('.') == std::string_view::npos) {
        return false;
    }
    // Check dot-separated reverse-DNS segments after the leading TLD segment
    // (e.g. "com.mitchellh.ghostty" -> "mitchellh", "ghostty";
    //  "org.telegram.desktop" -> "telegram", "desktop").
    std::size_t pos = prog.find('.');
    while (pos != std::string_view::npos) {
        const std::size_t start = pos + 1;
        const std::size_t next = prog.find('.', start);
        const std::string_view seg =
            (next == std::string_view::npos)
                ? prog.substr(start)
                : prog.substr(start, next - start);
        if (seg.size() >= 3) {
            for (const auto name : names) {
                if (seg == name) {
                    return true;
                }
            }
        }
        pos = next;
    }
    return false;
}

inline bool matchesAnySubstring(
    std::string_view prog,
    std::initializer_list<std::string_view> needles) {
    for (const auto needle : needles) {
        if (prog.find(needle) != std::string_view::npos) {
            return true;
        }
    }
    return false;
}

inline uint8_t classifyProgramName(std::string_view rawProgram) {
    const std::string prog = normalizeProgramId(rawProgram);
    if (prog.empty()) {
        return SMARTKEY_PROFILE_PROSE;
    }

    // Terminals and code-centric editors/IDEs: 100% hands-off
    if (matchesExactOrAppSegment(prog, {
            "alacritty", "kitty", "foot", "footclient", "ghostty",
            "wezterm", "wezterm-gui", "konsole", "gnome-terminal",
            "gnome-terminal-server", "kgx", "org.gnome.console", "ptyxis",
            "blackbox", "xterm", "urxvt", "st", "tilix", "terminator",
            "xfce4-terminal", "yakuake", "warp", "tabby", "rio",
            "code", "code-oss", "codium", "vscodium", "cursor", "windsurf",
            "zcode", "zed", "zed-editor", "nvim", "nvim-qt", "neovide", "vim",
            "gvim", "emacs", "helix", "sublime_text", "sublimetext", "subl",
            "idea", "clion", "pycharm", "rustrover", "goland", "webstorm",
            "datagrip", "phpstorm", "rider", "rubymine", "aqua", "fleet",
            "mps", "android-studio", "androidstudio", "rstudio", "qtcreator",
            "geany", "lapce", "lite-xl", "kakoune", "micro",
            "cmd", "conhost", "openconsole", "powershell", "pwsh",
            "wt", "windowsterminal", "mintty", "devenv", "notepad++",
            "unikey", "unikeynt", "evkey", "evkey64", "evkey32",
            "openkey", "openkey64", "openkey32"
        }) ||
        matchesAnySubstring(prog, {"terminal", "jetbrains-", "jetbrains.", "androidstudio"})) {
        return SMARTKEY_PROFILE_BYPASS;
    }

    if (matchesExactOrAppSegment(prog, {
            "firefox", "firefox-developer-edition", "librewolf", "waterfox",
            "zen", "zen-bin", "zen_browser", "chromium", "chrome",
            "google-chrome", "google-chrome-stable", "brave", "brave-browser",
            "vivaldi", "vivaldi-stable", "epiphany", "microsoft-edge",
            "msedge", "edge", "opera", "arc", "thorium", "floorp",
            "mullvad-browser", "ungoogled-chromium", "falkon", "qutebrowser"
        }) ||
        matchesAnySubstring(prog, {"firefox", "chromium", "chrome", "msedge"})) {
        return SMARTKEY_PROFILE_BROWSER;
    }

    if (matchesExactOrAppSegment(prog, {
            "discord", "vesktop", "legcord", "webcord", "telegram",
            "telegram-desktop", "org.telegram.desktop", "slack", "signal",
            "signal-desktop", "element", "element-desktop", "riot", "fractal",
            "caprine", "teams", "ms-teams", "zalo"
        }) ||
        matchesAnySubstring(prog, {"discord", "telegram", "slack", "signal"})) {
        return SMARTKEY_PROFILE_CHAT;
    }

    return SMARTKEY_PROFILE_PROSE;
}

inline bool isSmartKeyBoundaryChar(uint32_t cp) {
    return cp == ' ' || cp == '\t' || cp == ',' || cp == '.' || cp == '!' ||
           cp == '?' || cp == ';' || cp == ':' || cp == ')' || cp == ']' ||
           cp == '}' || cp == '"' || cp == '(' || cp == '[' || cp == '{' ||
           cp == '`' || cp == 0x201C || cp == 0x201D;
}

/// Returns true only for keys capable of triggering a mid-word `fcitx5-lotus` uinput burst
/// (Telex vowel/consonant marks, tones, undo `z`, `w`, and bracket-transform keys).
inline bool isTelexBurstTriggerChar(uint32_t cp) {
    if (cp == '[' || cp == ']' || cp == '{' || cp == '}') {
        return true;
    }
    if (cp >= 'A' && cp <= 'Z') {
        cp = cp - 'A' + 'a';
    }
    return cp == 'a' || cp == 'e' || cp == 'o' || cp == 'd' || cp == 'w' ||
           cp == 's' || cp == 'f' || cp == 'r' || cp == 'x' || cp == 'j' ||
           cp == 'z';
}

/// Returns true for key events synthesized by `fcitx5-lotus`'s Wayland virtual keyboard
/// (`LotusWlrVirtualKeyboard`): either non-boundary non-ASCII Unicode runes (precomposed
/// Vietnamese characters) or ASCII letters / space emitted on number-row keycodes `10..21`
/// (`kTextKeys[0..11] + 8` in `lotus-wlr-virtual-keyboard.cpp`).
inline bool isSyntheticVkKey(uint32_t keycode, uint32_t cp) {
    if (cp >= 0x80 && !isSmartKeyBoundaryChar(cp)) {
        return true;
    }
    if (keycode >= 10 && keycode <= 21) {
        return (cp >= 'a' && cp <= 'z') || (cp >= 'A' && cp <= 'Z') ||
               cp == ' ';
    }
    return false;
}

/// On `frontend:dbus`, only IM modules that advertise `CapabilityFlag::KeyEventOrderFix`
/// (GTK3, Qt5/Qt6) actually deliver `ForwardKey` events; GTK4 (`libim-fcitx5.so`) and
/// SDL drop `ForwardKey` as a no-op stub.
inline bool canForwardBackspace(std::string_view frontend,
                                CapabilityFlags flags) {
    if (frontend == "dbus") {
        return flags.test(CapabilityFlag::KeyEventOrderFix);
    }
    return true;
}

/// Suppresses client-emitted `InputContextReset` echoes triggered by SmartKey's own
/// BackSpace + commit replacement burst (common on GTK/Gecko Wayland frontends during undo).
struct SelfReplaceResetGuard {
    static constexpr uint64_t kGuardMs = 150;

    uint64_t deadlineMs = 0;

    void markSelfReplace(uint64_t nowMs) { deadlineMs = nowMs + kGuardMs; }
    void clear() { deadlineMs = 0; }
    bool shouldIgnoreClientReset(bool isSelfCommitting,
                                 bool hasPendingDelayedCommit,
                                 uint64_t nowMs) const {
        return isSelfCommitting || hasPendingDelayedCommit ||
               (deadlineMs != 0 && nowMs <= deadlineMs);
    }
};

/// Pure state machine tracking `fcitx5-lotus` uinput replacement bursts, synthetic echo suppression,
/// and pending filtered word-break boundaries (`CommitStringEvent` deferred evaluation).
struct LotusBridgeTracker {
    /// Broad "Lotus may still be mutating the client" window, used ONLY for surrounding-text
    /// reconciliation guards, VK-echo bookkeeping, and boundary queuing. Exceeds `fcitx5-lotus`'s
    /// `kReplacementAckSlackMs = 200` + preDelay (<=20ms) + postDelay (10ms).
    static constexpr uint64_t kBurstInitialWindowMs = 350;
    static constexpr uint64_t kBurstEchoGraceMs = 300;

    /// Narrow window in which a `BackSpace`/`Left`/`Delete` may be a synthetic Lotus echo.
    /// Calibrated on 180 traced uinput bursts: trigger -> first echo <= 19 ms (with
    /// `DefaultCommitInterval=10`; the default 20 ms preDelay adds <= 10 ms), echo -> echo /
    /// `Pause` gaps <= 9 ms. Traced user BackSpaces arrive >= 144 ms after a letter and autorepeat
    /// at 40 ms; nothing here measures that, the separation is empirical. Ordinary letters must
    /// NOT clear the echo deadline (key rollover < 20 ms would leak the echoes). The old
    /// 350/300 ms window swallowed user BackSpaces and desynced the shadow buffer
    /// (`kiểu s<BS>cos` -> buffer `scos` -> autocorrect `sóc` deleting 4 chars).
    /// Raise these only if Lotus `Default*Interval`/`PostDelay` are configured far above defaults.
    static constexpr uint64_t kEchoBsFirstWindowMs = 45;
    static constexpr uint64_t kEchoBsChainGapMs = 30;

    uint64_t burstDeadlineMs = 0;
    uint64_t echoBsDeadlineMs = 0;
    uint64_t lastUserBackspaceMs = 0;
    uint32_t pendingBoundaryCp = 0;
    bool hasPendingBoundary = false;
    bool suppressPostKey = false;
    bool sawLotusActivityInWord = false;
    bool selfCommitting = false;
    std::vector<uint32_t> pendingPostBoundaryChars;
    std::string vkBoundaryCommitUtf8;

    /// A key that may make Lotus start a replacement burst (Telex trigger, boundary, ...).
    void armBurst(uint64_t nowMs) {
        burstDeadlineMs = nowMs + kBurstInitialWindowMs;
        echoBsDeadlineMs = nowMs + kEchoBsFirstWindowMs;
    }
    /// Evidence that a burst is in flight (echo, `Pause` anchor, VK rune, intermediate commit).
    /// Extends the echo window only by the short inter-echo gap — never self-sustaining for
    /// human-paced (>= 40 ms autorepeat) BackSpaces.
    void rearmBurstEcho(uint64_t nowMs) {
        burstDeadlineMs = nowMs + kBurstEchoGraceMs;
        echoBsDeadlineMs = nowMs + kEchoBsChainGapMs;
    }
    void clearBurst() {
        burstDeadlineMs = 0;
        echoBsDeadlineMs = 0;
    }
    bool isInBurst(uint64_t nowMs) const {
        return burstDeadlineMs != 0 && nowMs <= burstDeadlineMs;
    }
    bool expectsEchoBackspace(uint64_t nowMs) const {
        return echoBsDeadlineMs != 0 && nowMs <= echoBsDeadlineMs;
    }

    /// Diagnostics: a `Pause` anchor shortly after a BackSpace we classified as the user's means
    /// that BackSpace may have been a late Lotus echo (trace label `late_echo_suspect`).
    static constexpr uint64_t kLateEchoLookbackMs = 120;
    void noteUserBackspace(uint64_t nowMs) { lastUserBackspaceMs = nowMs; }
    void clearUserBackspace() { lastUserBackspaceMs = 0; }
    bool takeLateEchoSuspect(uint64_t nowMs) {
        const bool suspect = lastUserBackspaceMs != 0 &&
                             nowMs >= lastUserBackspaceMs &&
                             nowMs - lastUserBackspaceMs <= kLateEchoLookbackMs;
        lastUserBackspaceMs = 0;
        return suspect;
    }

    void setSuppressPost(bool v) { suppressPostKey = v; }
    bool takeSuppressPost() {
        const bool v = suppressPostKey;
        suppressPostKey = false;
        return v;
    }

    void setBoundary(uint32_t cp) {
        pendingBoundaryCp = cp;
        hasPendingBoundary = true;
    }
    uint32_t boundaryCp() const { return pendingBoundaryCp; }
    uint32_t takeBoundary() {
        const uint32_t cp = pendingBoundaryCp;
        pendingBoundaryCp = 0;
        hasPendingBoundary = false;
        return cp;
    }
    void clearBoundary() {
        pendingBoundaryCp = 0;
        hasPendingBoundary = false;
        pendingPostBoundaryChars.clear();
        vkBoundaryCommitUtf8.clear();
    }

    void markActivity() { sawLotusActivityInWord = true; }
    bool hasActivityInWord() const { return sawLotusActivityInWord; }
    bool takeActivityInWord() {
        const bool v = sawLotusActivityInWord;
        sawLotusActivityInWord = false;
        return v;
    }

    void pushPostBoundaryChar(uint32_t cp) {
        pendingPostBoundaryChars.push_back(cp);
    }
    std::vector<uint32_t> takePostBoundaryChars() {
        auto out = std::move(pendingPostBoundaryChars);
        pendingPostBoundaryChars.clear();
        return out;
    }

    void appendVkBoundaryCommit(std::string_view s) {
        vkBoundaryCommitUtf8.append(s);
    }
    const std::string &vkBoundaryCommit() const {
        return vkBoundaryCommitUtf8;
    }
    std::string takeVkBoundaryCommit() {
        auto out = std::move(vkBoundaryCommitUtf8);
        vkBoundaryCommitUtf8.clear();
        return out;
    }

    void reset() {
        burstDeadlineMs = 0;
        echoBsDeadlineMs = 0;
        lastUserBackspaceMs = 0;
        pendingBoundaryCp = 0;
        hasPendingBoundary = false;
        suppressPostKey = false;
        sawLotusActivityInWord = false;
        pendingPostBoundaryChars.clear();
        vkBoundaryCommitUtf8.clear();
    }
};

/// Smooths same-packet (`<= 2 ms`) key rolls on Wayland when `fcitx5-lotus` is active so
/// Fcitx5 flushes an unfiltered key on the IM Wayland socket before Lotus triggers a
/// synchronous `zwp_virtual_keyboard_v1` roundtrip on its separate socket.
struct LotusSameBatchPacer {
    static constexpr uint64_t kSameBatchThresholdMs = 2;
    static constexpr uint64_t kPaceDelayUsec = 5000;
    static constexpr std::size_t kMaxQueueLen = 32;

    struct QueuedKey {
        Key rawKey{};
        int time = 0;
        bool releaseSeen = false;
        int releaseTime = 0;
    };

    uint64_t lastPassCharMs = 0;
    bool hasLastPassChar = false;
    bool replaying = false;
    std::vector<QueuedKey> queue{};
    std::unique_ptr<EventSourceTime> timer{};

    void noteForwardedChar(uint64_t nowMs) {
        hasLastPassChar = true;
        lastPassCharMs = nowMs;
    }

    void clearLastForwardedChar() {
        hasLastPassChar = false;
        lastPassCharMs = 0;
    }

    bool isFull() const { return queue.size() >= kMaxQueueLen; }

    bool shouldPacePress(uint64_t nowMs, bool isCharOrBoundary) const {
        if (replaying) {
            return false;
        }
        if (!queue.empty()) {
            return true;
        }
        return hasLastPassChar && isCharOrBoundary &&
               nowMs >= lastPassCharMs &&
               (nowMs - lastPassCharMs) <= kSameBatchThresholdMs;
    }

    void enqueue(const Key &rawKey, int time) {
        queue.push_back(QueuedKey{rawKey, time, false, 0});
    }

    bool interceptRelease(const Key &rawKey, int time) {
        for (auto &entry : queue) {
            if (entry.releaseSeen) {
                continue;
            }
            const bool matches =
                (rawKey.code() != 0 && entry.rawKey.code() == rawKey.code()) ||
                (rawKey.code() == 0 && entry.rawKey.sym() == rawKey.sym());
            if (matches) {
                entry.releaseSeen = true;
                entry.releaseTime = time;
                return true;
            }
        }
        return false;
    }

    bool hasQueued() const { return !queue.empty(); }

    bool popFront(QueuedKey &out) {
        if (queue.empty()) {
            return false;
        }
        out = queue.front();
        queue.erase(queue.begin());
        return true;
    }

    void setTimer(std::unique_ptr<EventSourceTime> nextTimer) {
        if (timer) {
            timer->setEnabled(false);
        }
        timer = std::move(nextTimer);
    }

    void cancelAll() {
        if (timer) {
            timer->setEnabled(false);
            timer.reset();
        }
        queue.clear();
        hasLastPassChar = false;
        lastPassCharMs = 0;
    }
};

} // namespace fcitx::smartkey

#endif // FCITX5_SMARTKEY_LOTUS_BRIDGE_H
