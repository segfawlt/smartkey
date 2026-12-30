/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

#ifndef FCITX5_SMARTKEY_ADDON_H
#define FCITX5_SMARTKEY_ADDON_H

#include <algorithm>
#include <atomic>
#include <cctype>
#include <cerrno>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <fcntl.h>
#include <filesystem>
#include <initializer_list>
#include <memory>
#include <string>
#include <string_view>
#include <sys/stat.h>
#include <unistd.h>
#include <utility>
#include <vector>

#include <fcitx-config/configuration.h>
#include <fcitx-config/enum.h>
#include <fcitx-config/iniparser.h>
#include <fcitx-config/option.h>
#include <fcitx-config/rawconfig.h>
#include <fcitx-utils/capabilityflags.h>
#include <fcitx-utils/event.h>
#include <fcitx-utils/handlertable.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addoninstance.h>
#include <fcitx/addonmanager.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputcontextproperty.h>
#include <fcitx/instance.h>

#include "smartkey.h"

namespace fcitx::smartkey {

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

inline bool isGeckoBrowserProgram(std::string_view rawProgram) {
    const std::string prog = normalizeProgramId(rawProgram);
    if (prog.empty()) {
        return false;
    }
    return matchesExactOrAppSegment(prog, {
            "firefox", "firefox-esr", "firefox-developer-edition",
            "firefox-nightly", "librewolf", "waterfox", "zen", "zen-bin",
            "zen-browser", "zen_browser", "floorp", "mullvad-browser",
            "tor-browser", "icecat", "pale-moon", "palemoon", "seamonkey"
        }) ||
        matchesAnySubstring(prog, {
            "firefox", "zen-browser", "zen_browser", "librewolf",
            "waterfox", "floorp", "mullvad-browser"
        });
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

inline uint32_t countUtf8Chars(std::string_view s) {
    uint32_t count = 0;
    for (unsigned char b : s) {
        if ((b & 0xC0) != 0x80) {
            ++count;
        }
    }
    return count;
}

inline std::size_t stepUtf8Codepoint(std::string_view text, std::size_t idx) {
    if (idx >= text.size()) {
        return text.size();
    }
    const unsigned char b = static_cast<unsigned char>(text[idx]);
    std::size_t len = 1;
    if (b < 0x80) {
        len = 1;
    } else if ((b & 0xE0) == 0xC0) {
        len = 2;
    } else if ((b & 0xF0) == 0xE0) {
        len = 3;
    } else if ((b & 0xF8) == 0xF0) {
        len = 4;
    }
    if (idx + len > text.size()) {
        return text.size();
    }
    for (std::size_t k = 1; k < len; ++k) {
        if ((static_cast<unsigned char>(text[idx + k]) & 0xC0) != 0x80) {
            return idx + 1;
        }
    }
    return idx + len;
}

inline uint32_t decodeUtf8Codepoint(std::string_view text, std::size_t idx,
                                    std::size_t &nextIdx) {
    if (idx >= text.size()) {
        nextIdx = text.size();
        return 0xFFFD;
    }
    const unsigned char b0 = static_cast<unsigned char>(text[idx]);
    if (b0 < 0x80) {
        nextIdx = idx + 1;
        return b0;
    }
    if (b0 >= 0xC2 && b0 <= 0xDF && idx + 1 < text.size()) {
        const unsigned char b1 = static_cast<unsigned char>(text[idx + 1]);
        if ((b1 & 0xC0) == 0x80) {
            nextIdx = idx + 2;
            return ((static_cast<uint32_t>(b0 & 0x1F) << 6) |
                    static_cast<uint32_t>(b1 & 0x3F));
        }
    } else if (b0 >= 0xE0 && b0 <= 0xEF && idx + 2 < text.size()) {
        const unsigned char b1 = static_cast<unsigned char>(text[idx + 1]);
        const unsigned char b2 = static_cast<unsigned char>(text[idx + 2]);
        const bool validLead =
            (b0 != 0xE0 || b1 >= 0xA0) && (b0 != 0xED || b1 <= 0x9F);
        if (validLead && (b1 & 0xC0) == 0x80 && (b2 & 0xC0) == 0x80) {
            nextIdx = idx + 3;
            return ((static_cast<uint32_t>(b0 & 0x0F) << 12) |
                    (static_cast<uint32_t>(b1 & 0x3F) << 6) |
                    static_cast<uint32_t>(b2 & 0x3F));
        }
    } else if (b0 >= 0xF0 && b0 <= 0xF4 && idx + 3 < text.size()) {
        const unsigned char b1 = static_cast<unsigned char>(text[idx + 1]);
        const unsigned char b2 = static_cast<unsigned char>(text[idx + 2]);
        const unsigned char b3 = static_cast<unsigned char>(text[idx + 3]);
        const bool validLead =
            (b0 != 0xF0 || b1 >= 0x90) && (b0 != 0xF4 || b1 <= 0x8F);
        if (validLead && (b1 & 0xC0) == 0x80 && (b2 & 0xC0) == 0x80 &&
            (b3 & 0xC0) == 0x80) {
            nextIdx = idx + 4;
            return ((static_cast<uint32_t>(b0 & 0x07) << 18) |
                    (static_cast<uint32_t>(b1 & 0x3F) << 12) |
                    (static_cast<uint32_t>(b2 & 0x3F) << 6) |
                    static_cast<uint32_t>(b3 & 0x3F));
        }
    }
    nextIdx = idx + 1;
    return 0xFFFD;
}

inline bool isUnicodeWordCodepoint(uint32_t cp) {
    if (cp < 0x80) {
        return (cp >= 'a' && cp <= 'z') || (cp >= 'A' && cp <= 'Z') ||
               (cp >= '0' && cp <= '9') || cp == '_';
    }
    if (cp < 0x00C0 || cp == 0x00D7 || cp == 0x00F7) {
        return false;
    }
    if ((cp >= 0x2000 && cp <= 0x206F) || (cp >= 0x20A0 && cp <= 0x2BFF) ||
        (cp >= 0x3000 && cp <= 0x303F) || (cp >= 0xFF01 && cp <= 0xFF0F) ||
        (cp >= 0xFF1A && cp <= 0xFF20) || (cp >= 0xFF3B && cp <= 0xFF40) ||
        (cp >= 0xFF5B && cp <= 0xFF65) || (cp >= 0xFFF0 && cp <= 0xFFFF)) {
        return false;
    }
    return true;
}

inline bool hasPrecedingWordChar(std::string_view text, uint32_t cursorChars,
                                 uint32_t deleteChars) {
    if (deleteChars == 0 || cursorChars <= deleteChars ||
        cursorChars > 16384) {
        return false;
    }
    const uint32_t precedingCharIdx = cursorChars - deleteChars - 1;
    std::size_t byteIdx = 0;
    for (uint32_t cp = 0; cp < precedingCharIdx; ++cp) {
        if (byteIdx >= text.size()) {
            return false;
        }
        byteIdx = stepUtf8Codepoint(text, byteIdx);
    }
    if (byteIdx >= text.size()) {
        return false;
    }
    std::size_t nextIdx = byteIdx;
    const uint32_t prevCp = decodeUtf8Codepoint(text, byteIdx, nextIdx);
    return isUnicodeWordCodepoint(prevCp);
}

inline bool isWaylandFrontend(std::string_view frontend) {
    return frontend == "wayland" || frontend == "wayland_v2";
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

enum class DeleteCheckVerdict : uint8_t {
    NoCheck,
    StalePreCommit,
    Confirmed,
    DroppedDeletion,
    Inconclusive,
};

/// Extracts a bounded Unicode-scalar window around `cursorChars` (Fcitx5 SurroundingText uses
/// Unicode scalar counts, not UTF-8 byte offsets), marking the cursor with `|`.
inline std::string extractSurroundingSlice(std::string_view text,
                                           uint32_t cursorChars,
                                           uint32_t anchorChars,
                                           uint32_t maxBefore = 24,
                                           uint32_t maxAfter = 8) {
    if (cursorChars > 16384) {
        return "<cursor=" + std::to_string(cursorChars) +
               " bytes=" + std::to_string(text.size()) + ">";
    }

    const std::size_t ringCap = static_cast<std::size_t>(maxBefore) + 1;
    std::size_t stackRing[65]{};
    std::vector<std::size_t> heapRing;
    std::size_t *ring = stackRing;
    if (ringCap > 65) {
        heapRing.resize(ringCap, 0);
        ring = heapRing.data();
    }

    std::size_t cursorByte = 0;
    for (uint32_t cp = 0; cp < cursorChars; ++cp) {
        if (cursorByte >= text.size()) {
            return "<invalid-cursor>";
        }
        cursorByte = stepUtf8Codepoint(text, cursorByte);
        ring[(cp + 1) % ringCap] = cursorByte;
    }

    const bool truncatedBefore = cursorChars > maxBefore;
    const std::size_t beforeStartByte =
        truncatedBefore ? ring[(cursorChars - maxBefore) % ringCap] : 0;

    std::size_t afterEndByte = cursorByte;
    for (uint32_t a = 0; a < maxAfter && afterEndByte < text.size(); ++a) {
        afterEndByte = stepUtf8Codepoint(text, afterEndByte);
    }
    const bool truncatedAfter = afterEndByte < text.size();

    std::string out;
    out.reserve((cursorByte - beforeStartByte) + (afterEndByte - cursorByte) + 24);
    if (truncatedBefore) {
        out.append("\xE2\x80\xA6");
    }
    out.append(text.substr(beforeStartByte, cursorByte - beforeStartByte));
    out.push_back('|');
    out.append(text.substr(cursorByte, afterEndByte - cursorByte));
    if (truncatedAfter) {
        out.append("\xE2\x80\xA6");
    }
    if (anchorChars != cursorChars) {
        out.append(" [sel=");
        out.append(std::to_string(anchorChars));
        out.push_back(']');
    }
    return out;
}

/// Tracks whether `InputContext::surroundingText()` has received a fresh
/// client update since the last client-mutating key/commit event, verifies
/// that `deleteSurroundingText` deletions actually landed, and latches a
/// per-`InputContext` circuit breaker (`surroundingUntrusted`) when an app
/// drops a deletion or ignores consecutive deletions.
struct SurroundingSyncTracker {
    static constexpr uint32_t kPrefixTailCap = 16;
    static constexpr uint32_t kMaxUnansweredDeletes = 3;
    static constexpr uint32_t kSnapshotBeforeChars = 32;
    static constexpr uint32_t kSnapshotAfterChars = 16;

    struct PendingDeleteCheck {
        bool active = false;
        bool atBufferStart = false;
        uint32_t preCursorChars = 0;
        uint32_t delStartCp = 0;
        uint32_t deleteChars = 0;
        uint32_t insertedChars = 0;
        uint32_t prefixTailChars = 0;
        uint32_t expectedSuccessCursor = 0;
        std::string prefixTailUtf8;
        std::string deletedUtf8;
        std::string insertedUtf8;
        std::string preTailUtf8;
        std::string expectedSuccessSuffix;

        void clear() {
            active = false;
            atBufferStart = false;
            preCursorChars = 0;
            delStartCp = 0;
            deleteChars = 0;
            insertedChars = 0;
            prefixTailChars = 0;
            expectedSuccessCursor = 0;
            prefixTailUtf8.clear();
            deletedUtf8.clear();
            insertedUtf8.clear();
            preTailUtf8.clear();
            expectedSuccessSuffix.clear();
        }
    };

    bool surroundingSynced = false;
    bool surroundingUntrusted = false;
    bool awaitingUpdateSinceDelete = false;
    bool hasLastSnapshot = false;
    std::size_t lastTextBytes = 0;
    uint32_t lastCursorChars = 0;
    uint32_t lastAnchorChars = 0;
    std::string lastWindowSlice;
    uint32_t unansweredDeletes = 0;
    PendingDeleteCheck pendingCheck_{};

    void recordSnapshot(std::string_view text, uint32_t cursorChars,
                        uint32_t anchorChars) {
        hasLastSnapshot = true;
        lastTextBytes = text.size();
        lastCursorChars = cursorChars;
        lastAnchorChars = anchorChars;
        lastWindowSlice = extractSurroundingSlice(
            text, cursorChars, anchorChars, kSnapshotBeforeChars,
            kSnapshotAfterChars);
    }
    void seedPreMutationSnapshot(std::string_view text, uint32_t cursorChars,
                                 uint32_t anchorChars) {
        if (!hasLastSnapshot) {
            recordSnapshot(text, cursorChars, anchorChars);
        }
    }
    bool onSurroundingUpdated(std::string_view text, uint32_t cursorChars,
                              uint32_t anchorChars) {
        std::string slice = extractSurroundingSlice(
            text, cursorChars, anchorChars, kSnapshotBeforeChars,
            kSnapshotAfterChars);
        if (hasLastSnapshot && lastTextBytes == text.size() &&
            lastCursorChars == cursorChars && lastAnchorChars == anchorChars &&
            lastWindowSlice == slice) {
            return false;
        }
        hasLastSnapshot = true;
        lastTextBytes = text.size();
        lastCursorChars = cursorChars;
        lastAnchorChars = anchorChars;
        lastWindowSlice = std::move(slice);
        markSurroundingUpdated();
        return true;
    }

    void markClientMutated() {
        surroundingSynced = false;
        pendingCheck_.clear();
    }
    void markSurroundingUpdated() {
        surroundingSynced = true;
        awaitingUpdateSinceDelete = false;
        unansweredDeletes = 0;
    }
    void reset() {
        surroundingSynced = false;
        awaitingUpdateSinceDelete = false;
        pendingCheck_.clear();
    }
    void resetTrust() {
        reset();
        surroundingUntrusted = false;
        unansweredDeletes = 0;
        hasLastSnapshot = false;
        lastTextBytes = 0;
        lastCursorChars = 0;
        lastAnchorChars = 0;
        lastWindowSlice.clear();
    }

    bool canInspectSurrounding(bool hasSurroundingCap,
                               bool isSurroundingValid, uint32_t cursor,
                               uint32_t deleteChars,
                               std::string_view /*frontend*/) const {
        return hasSurroundingCap && isSurroundingValid &&
               cursor >= deleteChars && surroundingSynced;
    }

    bool canUseDeleteSurrounding(bool hasSurroundingCap,
                                 bool isSurroundingValid, uint32_t cursor,
                                 uint32_t deleteChars,
                                 std::string_view frontend,
                                 std::string_view appProgram = {}) const {
        if (isWaylandFrontend(frontend) && isGeckoBrowserProgram(appProgram)) {
            return false;
        }
        return !surroundingUntrusted && hasSurroundingCap &&
               isSurroundingValid && cursor >= deleteChars &&
               (!isWaylandFrontend(frontend) || surroundingSynced);
    }

    void checkUnansweredBeforeDelete(bool fallbackAvailable) {
        if (awaitingUpdateSinceDelete) {
            ++unansweredDeletes;
            awaitingUpdateSinceDelete = false;
            if (fallbackAvailable &&
                unansweredDeletes >= kMaxUnansweredDeletes) {
                surroundingUntrusted = true;
            }
        }
    }

    void armDeleteCheck(std::string_view preText, uint32_t preCursorChars,
                        uint32_t deleteChars, std::string_view insertedUtf8,
                        bool preSynced = true) {
        surroundingSynced = false;
        awaitingUpdateSinceDelete = true;
        pendingCheck_.clear();
        if (!preSynced || deleteChars == 0 || insertedUtf8.empty() ||
            preCursorChars < deleteChars || preCursorChars > 16384) {
            return;
        }
        const uint32_t delStartCp = preCursorChars - deleteChars;
        const uint32_t prefixTailStartCp =
            (delStartCp > kPrefixTailCap) ? (delStartCp - kPrefixTailCap) : 0;

        std::size_t byteIdx = 0;
        std::size_t prefixTailStartByte = 0;
        std::size_t delStartByte = 0;
        for (uint32_t cp = 0; cp < preCursorChars; ++cp) {
            if (cp == prefixTailStartCp) {
                prefixTailStartByte = byteIdx;
            }
            if (cp == delStartCp) {
                delStartByte = byteIdx;
            }
            if (byteIdx >= preText.size()) {
                return;
            }
            byteIdx = stepUtf8Codepoint(preText, byteIdx);
        }
        const std::size_t preCursorByte = byteIdx;

        pendingCheck_.active = true;
        pendingCheck_.atBufferStart = (delStartCp == 0);
        pendingCheck_.preCursorChars = preCursorChars;
        pendingCheck_.delStartCp = delStartCp;
        pendingCheck_.deleteChars = deleteChars;
        pendingCheck_.prefixTailChars = delStartCp - prefixTailStartCp;
        pendingCheck_.prefixTailUtf8 = std::string(preText.substr(
            prefixTailStartByte, delStartByte - prefixTailStartByte));
        const std::string_view deletedUtf8 =
            preText.substr(delStartByte, preCursorByte - delStartByte);
        pendingCheck_.deletedUtf8 = std::string(deletedUtf8);
        pendingCheck_.insertedUtf8 = std::string(insertedUtf8);
        pendingCheck_.preTailUtf8 = pendingCheck_.prefixTailUtf8;
        pendingCheck_.preTailUtf8.append(deletedUtf8);
        pendingCheck_.expectedSuccessSuffix = pendingCheck_.prefixTailUtf8;
        pendingCheck_.expectedSuccessSuffix.append(insertedUtf8);

        const uint32_t insertedChars = countUtf8Chars(insertedUtf8);
        pendingCheck_.insertedChars = insertedChars;
        pendingCheck_.expectedSuccessCursor = delStartCp + insertedChars;
    }

    DeleteCheckVerdict verifyPendingDelete(std::string_view text,
                                           uint32_t cursorChars,
                                           uint32_t anchorChars) {
        if (!pendingCheck_.active) {
            return DeleteCheckVerdict::NoCheck;
        }
        if (cursorChars > 16384) {
            pendingCheck_.clear();
            return DeleteCheckVerdict::Inconclusive;
        }
        std::size_t cursorByte = 0;
        for (uint32_t cp = 0; cp < cursorChars; ++cp) {
            if (cursorByte >= text.size()) {
                pendingCheck_.clear();
                return DeleteCheckVerdict::Inconclusive;
            }
            cursorByte = stepUtf8Codepoint(text, cursorByte);
        }
        const std::string_view before = text.substr(0, cursorByte);

        const bool confirmedMatch =
            cursorChars == pendingCheck_.expectedSuccessCursor &&
            before.ends_with(pendingCheck_.expectedSuccessSuffix);
        if (confirmedMatch) {
            pendingCheck_.clear();
            awaitingUpdateSinceDelete = false;
            unansweredDeletes = 0;
            surroundingSynced = true;
            return DeleteCheckVerdict::Confirmed;
        }

        if (anchorChars == cursorChars && !pendingCheck_.insertedUtf8.empty() &&
            before.ends_with(pendingCheck_.insertedUtf8)) {
            const std::string_view beforeWithoutInsert = before.substr(
                0, before.size() - pendingCheck_.insertedUtf8.size());
            bool droppedMatch = false;
            std::size_t remByte = 0;
            for (uint32_t remChars = 1; remChars <= pendingCheck_.deleteChars;
                 ++remChars) {
                if (remByte >= pendingCheck_.deletedUtf8.size()) {
                    break;
                }
                remByte = stepUtf8Codepoint(pendingCheck_.deletedUtf8, remByte);
                const std::string_view remPrefix =
                    std::string_view(pendingCheck_.deletedUtf8)
                        .substr(0, remByte);
                const uint32_t expectedCursor =
                    pendingCheck_.delStartCp + remChars +
                    pendingCheck_.insertedChars;
                bool suffixMatches = false;
                if (pendingCheck_.atBufferStart) {
                    suffixMatches =
                        cursorChars == expectedCursor &&
                        beforeWithoutInsert == remPrefix;
                } else if (beforeWithoutInsert.ends_with(remPrefix)) {
                    const std::string_view beforeRem =
                        beforeWithoutInsert.substr(
                            0, beforeWithoutInsert.size() - remPrefix.size());
                    suffixMatches =
                        beforeRem.ends_with(pendingCheck_.prefixTailUtf8) &&
                        (cursorChars == expectedCursor ||
                         pendingCheck_.prefixTailChars >= 4);
                }
                if (suffixMatches) {
                    droppedMatch = true;
                    break;
                }
            }
            if (droppedMatch) {
                recordSnapshot(text, cursorChars, anchorChars);
                pendingCheck_.clear();
                surroundingUntrusted = true;
                surroundingSynced = false;
                awaitingUpdateSinceDelete = false;
                unansweredDeletes = 0;
                return DeleteCheckVerdict::DroppedDeletion;
            }
        }

        if (cursorChars == pendingCheck_.preCursorChars &&
            before.ends_with(pendingCheck_.preTailUtf8)) {
            return DeleteCheckVerdict::StalePreCommit;
        }

        const uint32_t deletedCursor =
            pendingCheck_.preCursorChars - pendingCheck_.deleteChars;
        if (cursorChars > deletedCursor &&
            cursorChars < pendingCheck_.preCursorChars) {
            const uint32_t remChars = cursorChars - deletedCursor;
            std::size_t remByte = 0;
            for (uint32_t k = 0; k < remChars &&
                                 remByte < pendingCheck_.deletedUtf8.size();
                 ++k) {
                remByte = stepUtf8Codepoint(pendingCheck_.deletedUtf8, remByte);
            }
            const std::string_view remPrefix =
                std::string_view(pendingCheck_.deletedUtf8).substr(0, remByte);
            bool partialPreCommitMatch = false;
            if (pendingCheck_.atBufferStart) {
                partialPreCommitMatch = (before == remPrefix);
            } else if (before.ends_with(remPrefix)) {
                const std::string_view beforeRem =
                    before.substr(0, before.size() - remPrefix.size());
                partialPreCommitMatch =
                    beforeRem.ends_with(pendingCheck_.prefixTailUtf8);
            }
            if (partialPreCommitMatch) {
                return DeleteCheckVerdict::StalePreCommit;
            }
        }

        if (cursorChars == deletedCursor &&
            pendingCheck_.expectedSuccessCursor != cursorChars &&
            before.ends_with(pendingCheck_.prefixTailUtf8)) {
            pendingCheck_.clear();
            awaitingUpdateSinceDelete = false;
            unansweredDeletes = 0;
            return DeleteCheckVerdict::StalePreCommit;
        }

        pendingCheck_.clear();
        return DeleteCheckVerdict::Inconclusive;
    }
};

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

    bool shouldPacePress(uint64_t nowMs, bool isCharOrBoundary) const {
        if (replaying || queue.size() >= kMaxQueueLen) {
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
    bool isFull() const { return queue.size() >= kMaxQueueLen; }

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

/// Appends RFC 8259 JSON-escaped UTF-8 to `out`, substituting `\ufffd` for invalid UTF-8 bytes
/// so every emitted trace line is guaranteed valid UTF-8 JSON.
inline void appendJsonEscaped(std::string &out, std::string_view sv) {
    const std::size_t n = sv.size();
    std::size_t i = 0;
    while (i < n) {
        const unsigned char b0 = static_cast<unsigned char>(sv[i]);
        if (b0 < 0x80) {
            switch (b0) {
            case '"':
                out.append("\\\"");
                break;
            case '\\':
                out.append("\\\\");
                break;
            case '\b':
                out.append("\\b");
                break;
            case '\f':
                out.append("\\f");
                break;
            case '\n':
                out.append("\\n");
                break;
            case '\r':
                out.append("\\r");
                break;
            case '\t':
                out.append("\\t");
                break;
            default:
                if (b0 < 0x20 || b0 == 0x7F) {
                    char buf[7]{};
                    std::snprintf(buf, sizeof(buf), "\\u%04x", b0);
                    out.append(buf, 6);
                } else {
                    out.push_back(static_cast<char>(b0));
                }
                break;
            }
            ++i;
            continue;
        }
        if (b0 >= 0xC2 && b0 <= 0xDF && i + 1 < n) {
            const unsigned char b1 = static_cast<unsigned char>(sv[i + 1]);
            if ((b1 & 0xC0) == 0x80) {
                out.append(sv.data() + i, 2);
                i += 2;
                continue;
            }
        } else if (b0 >= 0xE0 && b0 <= 0xEF && i + 2 < n) {
            const unsigned char b1 = static_cast<unsigned char>(sv[i + 1]);
            const unsigned char b2 = static_cast<unsigned char>(sv[i + 2]);
            const bool validLead = (b0 != 0xE0 || b1 >= 0xA0) &&
                                   (b0 != 0xED || b1 <= 0x9F);
            if (validLead && (b1 & 0xC0) == 0x80 && (b2 & 0xC0) == 0x80) {
                out.append(sv.data() + i, 3);
                i += 3;
                continue;
            }
        } else if (b0 >= 0xF0 && b0 <= 0xF4 && i + 3 < n) {
            const unsigned char b1 = static_cast<unsigned char>(sv[i + 1]);
            const unsigned char b2 = static_cast<unsigned char>(sv[i + 2]);
            const unsigned char b3 = static_cast<unsigned char>(sv[i + 3]);
            const bool validLead = (b0 != 0xF0 || b1 >= 0x90) &&
                                   (b0 != 0xF4 || b1 <= 0x8F);
            if (validLead && (b1 & 0xC0) == 0x80 && (b2 & 0xC0) == 0x80 &&
                (b3 & 0xC0) == 0x80) {
                out.append(sv.data() + i, 4);
                i += 4;
                continue;
            }
        }
        out.append("\\ufffd");
        ++i;
    }
}

inline void appendJsonString(std::string &out, std::string_view sv) {
    out.push_back('"');
    appendJsonEscaped(out, sv);
    out.push_back('"');
}

inline std::string formatSessionCompact(const SmartKeySessionSnapshot &snap) {
    const std::string_view mode =
        snap.mode_utf8 != nullptr ? std::string_view(snap.mode_utf8) : "Unknown";
    const std::string_view buf =
        (snap.buf_utf8 != nullptr && snap.buf_byte_len > 0)
            ? std::string_view(snap.buf_utf8, snap.buf_byte_len)
            : std::string_view{};
    const std::string_view aux =
        (snap.aux_utf8 != nullptr && snap.aux_byte_len > 0)
            ? std::string_view(snap.aux_utf8, snap.aux_byte_len)
            : std::string_view{};
    const std::string_view prev =
        (snap.prev_utf8 != nullptr && snap.prev_byte_len > 0)
            ? std::string_view(snap.prev_utf8, snap.prev_byte_len)
            : std::string_view{};

    std::string out;
    out.reserve(mode.size() + buf.size() + aux.size() + prev.size() + 24);
    if (mode == "Idle") {
        out.append("Idle");
    } else if (mode == "Composing") {
        out.append("Composing(");
        out.append(buf);
        if (!aux.empty()) {
            out.append(",peak=");
            out.append(aux);
        }
        out.push_back(')');
    } else if (mode == "PendingDot" || mode == "PendingSemi") {
        out.append(mode);
        out.push_back('(');
        out.append(buf);
        out.push_back(')');
    } else if (mode == "AfterWord") {
        out.append("AfterWord(");
        out.append(buf);
        out.append(",sp=");
        out.append(std::to_string(snap.trailing_count));
        out.push_back(')');
    } else if (mode == "JustAutocorrected") {
        out.append("JustAutocorrected(");
        out.append(buf);
        out.append("<-");
        out.append(aux);
        out.append(",tb=");
        out.append(std::to_string(snap.trailing_count));
        out.push_back(')');
    } else if (mode == "EditingRestored" || mode == "EditingPrevious" ||
               mode == "EditingPrevPair") {
        out.append(mode);
        out.push_back('(');
        out.append(buf);
        out.append("<-");
        out.append(aux);
        out.push_back(')');
    } else {
        out.append(mode);
    }
    if (!prev.empty()) {
        out.append("[prev=");
        out.append(prev);
        out.push_back(']');
    }
    if (!snap.lotus_composing) {
        out.append("[lc=0]");
    }
    return out;
}

struct SurroundingTraceDedup {
    bool valid = false;
    uint32_t cursor = 0;
    uint32_t anchor = 0;
    bool synced = false;
    std::string slice;

    bool shouldEmit(uint32_t c, uint32_t a, bool sy, std::string_view sl) {
        if (valid && cursor == c && anchor == a && synced == sy && slice == sl) {
            return false;
        }
        valid = true;
        cursor = c;
        anchor = a;
        synced = sy;
        slice.assign(sl);
        return true;
    }

    void reset() {
        valid = false;
        slice.clear();
    }
};

inline std::filesystem::path
ensureUidTempHome(const std::filesystem::path &baseTmp, uid_t uid) {
    if (baseTmp.empty()) {
        return {};
    }
    const auto candidate = baseTmp / ("smartkey-uid-" + std::to_string(uid));
    struct stat st{};
    if (::lstat(candidate.c_str(), &st) == 0) {
        if (!S_ISDIR(st.st_mode) || st.st_uid != uid) {
            return {};
        }
        (void)::chmod(candidate.c_str(), 0700);
        return candidate;
    }
    if (errno != ENOENT) {
        return {};
    }
    if (::mkdir(candidate.c_str(), 0700) != 0 && errno != EEXIST) {
        return {};
    }
    if (::lstat(candidate.c_str(), &st) != 0 || !S_ISDIR(st.st_mode) ||
        st.st_uid != uid) {
        return {};
    }
    (void)::chmod(candidate.c_str(), 0700);
    return candidate;
}

class TraceLogger {
public:
    static constexpr uint64_t kDefaultMaxFileBytes = 16ULL * 1024ULL * 1024ULL;

    TraceLogger() { lineBuf_.reserve(512); }
    ~TraceLogger() { closeIfOpen(); }

    TraceLogger(const TraceLogger &) = delete;
    TraceLogger &operator=(const TraceLogger &) = delete;

    void setLogDir(std::filesystem::path dir) {
        closeIfOpen();
        logDir_ = std::move(dir);
    }

    void setMaxFileBytes(uint64_t maxBytes) {
        maxFileBytes_ = maxBytes > 0 ? maxBytes : 1;
    }

    bool isOpen() const { return fd_ >= 0; }

    void closeIfOpen() {
        if (fd_ >= 0) {
            ::close(fd_);
            fd_ = -1;
        }
        openUtcDay_ = -1;
        bytesWritten_ = 0;
    }

    static std::string formatUtcDate(int64_t utcDays) {
        const int64_t z = utcDays + 719468;
        const int64_t era = (z >= 0 ? z : z - 146096) / 146097;
        const uint32_t doe = static_cast<uint32_t>(z - era * 146097);
        const uint32_t yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        const int64_t y = static_cast<int64_t>(yoe) + era * 400;
        const uint32_t doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        const uint32_t mp = (5 * doy + 2) / 153;
        const uint32_t d = doy - (153 * mp + 2) / 5 + 1;
        const uint32_t m = mp < 10 ? mp + 3 : mp - 9;
        const int year = static_cast<int>(m <= 2 ? y + 1 : y);
        char buf[36]{};
        std::snprintf(buf, sizeof(buf), "%04d-%02u-%02u", year, m, d);
        return std::string(buf);
    }

    uint64_t nextDeltaMs(uint64_t monoMs) {
        if (!hasLastMono_) {
            hasLastMono_ = true;
            lastMonoMs_ = monoMs;
            return 0;
        }
        const uint64_t delta = monoMs >= lastMonoMs_ ? (monoMs - lastMonoMs_) : 0;
        lastMonoMs_ = monoMs;
        return delta;
    }

    std::string &beginLine() {
        lineBuf_.clear();
        return lineBuf_;
    }

    void commitLine(uint64_t epochMs) {
        lineBuf_.push_back('\n');
        ensureOpen(epochMs);
        if (fd_ < 0) {
            return;
        }
        const char *ptr = lineBuf_.data();
        std::size_t remaining = lineBuf_.size();
        while (remaining > 0) {
            const ssize_t n = ::write(fd_, ptr, remaining);
            if (n > 0) {
                const auto written = static_cast<std::size_t>(n);
                ptr += written;
                remaining -= written;
                bytesWritten_ += written;
            } else if (n < 0 && errno == EINTR) {
                continue;
            } else {
                closeIfOpen();
                break;
            }
        }
    }

private:
    std::filesystem::path pathForDay(int64_t utcDay, bool rotated) const {
        std::string name = "trace-";
        name += formatUtcDate(utcDay);
        name += rotated ? ".jsonl.1" : ".jsonl";
        return logDir_ / name;
    }

    bool ensureSafeLogDir() const {
        std::error_code ec;
        std::filesystem::create_directories(logDir_, ec);
        struct stat dirSt{};
        if (::lstat(logDir_.c_str(), &dirSt) != 0 ||
            !S_ISDIR(dirSt.st_mode) || dirSt.st_uid != ::getuid()) {
            return false;
        }
        (void)::chmod(logDir_.c_str(), 0700);
        return true;
    }

    static int openSafeTraceFd(const std::filesystem::path &p, int extraFlags) {
        const int fd =
            ::open(p.c_str(),
                   O_CREAT | O_WRONLY | O_APPEND | O_CLOEXEC | O_NOFOLLOW |
                       extraFlags,
                   0600);
        if (fd < 0) {
            return -1;
        }
        struct stat st{};
        if (::fstat(fd, &st) != 0 || !S_ISREG(st.st_mode) ||
            st.st_uid != ::getuid()) {
            ::close(fd);
            return -1;
        }
        (void)::fchmod(fd, 0600);
        return fd;
    }

    void rotateActiveFile(int64_t utcDay) {
        closeIfOpen();
        if (!ensureSafeLogDir()) {
            return;
        }
        const auto activePath = pathForDay(utcDay, false);
        const auto rotatedPath = pathForDay(utcDay, true);
        struct stat actSt{};
        if (::lstat(activePath.c_str(), &actSt) == 0 &&
            !S_ISREG(actSt.st_mode)) {
            return;
        }
        struct stat rotSt{};
        if (::lstat(rotatedPath.c_str(), &rotSt) == 0 &&
            !S_ISREG(rotSt.st_mode)) {
            return;
        }
        std::error_code ec;
        std::filesystem::rename(activePath, rotatedPath, ec);
        const bool renamedOrAbsent =
            !ec || ec == std::errc::no_such_file_or_directory;
        fd_ = openSafeTraceFd(activePath, renamedOrAbsent ? O_TRUNC : 0);
        if (fd_ < 0) {
            return;
        }
        openUtcDay_ = utcDay;
        if (renamedOrAbsent) {
            bytesWritten_ = 0;
        } else {
            struct stat st{};
            bytesWritten_ = (::fstat(fd_, &st) == 0 && st.st_size > 0)
                                ? static_cast<uint64_t>(st.st_size)
                                : 0;
        }
    }

    void ensureOpen(uint64_t epochMs) {
        if (logDir_.empty()) {
            return;
        }
        const int64_t utcDay = static_cast<int64_t>(epochMs / 86400000ULL);
        if (fd_ >= 0 && openUtcDay_ != utcDay) {
            closeIfOpen();
        }
        if (fd_ >= 0 && bytesWritten_ >= maxFileBytes_) {
            rotateActiveFile(utcDay);
        }
        if (fd_ >= 0) {
            return;
        }

        if (!ensureSafeLogDir()) {
            return;
        }
        const auto activePath = pathForDay(utcDay, false);
        fd_ = openSafeTraceFd(activePath, 0);
        if (fd_ < 0) {
            return;
        }
        struct stat st{};
        if (::fstat(fd_, &st) == 0 && st.st_size > 0) {
            bytesWritten_ = static_cast<uint64_t>(st.st_size);
        } else {
            bytesWritten_ = 0;
        }
        openUtcDay_ = utcDay;
        if (bytesWritten_ >= maxFileBytes_) {
            rotateActiveFile(utcDay);
        }
    }

    std::filesystem::path logDir_;
    int fd_ = -1;
    int64_t openUtcDay_ = -1;
    uint64_t bytesWritten_ = 0;
    uint64_t maxFileBytes_ = kDefaultMaxFileBytes;
    uint64_t lastMonoMs_ = 0;
    bool hasLastMono_ = false;
    std::string lineBuf_;
};

class SmartKeyState final : public InputContextProperty {
public:
    SmartKeyState() : session_(smartkey_session_new()) {
        static std::atomic<uint32_t> nextId{1};
        icId_ = nextId.fetch_add(1, std::memory_order_relaxed);
    }
    ~SmartKeyState() override {
        cancelPendingDelayedCommit();
        cancelPacedKeys();
        if (session_ != nullptr) {
            smartkey_session_free(session_);
            session_ = nullptr;
        }
    }

    SmartKeyState(const SmartKeyState &) = delete;
    SmartKeyState &operator=(const SmartKeyState &) = delete;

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
    bool isLotusPacedQueueFull() const { return lotusPacer_.isFull(); }
    bool popPacedKey(LotusSameBatchPacer::QueuedKey &out) {
        return lotusPacer_.popFront(out);
    }
    void setPacedKeyTimer(std::unique_ptr<EventSourceTime> timer) {
        lotusPacer_.setTimer(std::move(timer));
    }
    void cancelPacedKeys() { lotusPacer_.cancelAll(); }
    bool isReplayingPacedKey() const { return lotusPacer_.replaying; }
    void setReplayingPacedKey(bool v) { lotusPacer_.replaying = v; }

    void seedPreMutationSnapshot(std::string_view text, uint32_t cursorChars,
                                 uint32_t anchorChars) {
        surroundingSync_.seedPreMutationSnapshot(text, cursorChars,
                                                 anchorChars);
    }
    bool onSurroundingUpdated(std::string_view text, uint32_t cursorChars,
                              uint32_t anchorChars) {
        return surroundingSync_.onSurroundingUpdated(text, cursorChars,
                                                     anchorChars);
    }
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
                                   std::string_view insertedUtf8,
                                   bool preSynced = true) {
        surroundingSync_.armDeleteCheck(preText, preCursorChars, deleteChars,
                                        insertedUtf8, preSynced);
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
    bool canInspectSurrounding(bool hasSurroundingCap,
                               bool isSurroundingValid, uint32_t cursor,
                               uint32_t deleteChars,
                               std::string_view frontend) const {
        return surroundingSync_.canInspectSurrounding(
            hasSurroundingCap, isSurroundingValid, cursor, deleteChars,
            frontend);
    }
    bool canUseDeleteSurrounding(bool hasSurroundingCap,
                                 bool isSurroundingValid, uint32_t cursor,
                                 uint32_t deleteChars,
                                 std::string_view frontend,
                                 std::string_view appProgram = {}) const {
        return surroundingSync_.canUseDeleteSurrounding(
            hasSurroundingCap, isSurroundingValid, cursor, deleteChars,
            frontend, appProgram);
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
