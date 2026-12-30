/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 *
 * Pure C++20 helpers, key decoding, GNOME/IBus context guards, and
 * surrounding-text deletion verification for `ibus-smartkey`.
 * Kept free of `smartkey.h` FFI symbols so unit/smoke logic stays decoupled.
 */

#pragma once

#include <algorithm>
#include <array>
#include <cctype>
#include <cerrno>
#include <cstdint>
#include <filesystem>
#include <string>
#include <string_view>
#include <sys/stat.h>
#include <unistd.h>
#include <vector>

#include <ibus.h>

namespace ibus::smartkey {

// Must match `SMARTKEY_KEY_*` in `crates/smartkey-ffi/include/smartkey.h`.
inline constexpr uint8_t kKeyChar = 0;
inline constexpr uint8_t kKeyBackSpace = 1;
inline constexpr uint8_t kKeyCtrlBackSpace = 2;
inline constexpr uint8_t kKeyEnter = 3;
inline constexpr uint8_t kKeyTab = 4;
inline constexpr uint8_t kKeyNavOrClick = 5;

inline std::filesystem::path
ensureUidTempHome(const std::filesystem::path &baseTmp, uid_t uid) {
    if (baseTmp.empty()) {
        return {};
    }
    const auto candidate = baseTmp / ("smartkey-uid-" + std::to_string(uid));
    struct stat st {};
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

inline std::string toAsciiLower(std::string_view s) {
    std::string out;
    out.reserve(s.size());
    for (unsigned char ch : s) {
        out.push_back(static_cast<char>(std::tolower(ch)));
    }
    return out;
}

inline std::string toAsciiUpper(std::string_view s) {
    std::string out;
    out.reserve(s.size());
    for (unsigned char ch : s) {
        out.push_back(static_cast<char>(std::toupper(ch)));
    }
    return out;
}

inline std::string_view trimAscii(std::string_view s) {
    while (!s.empty() && std::isspace(static_cast<unsigned char>(s.front()))) {
        s.remove_prefix(1);
    }
    while (!s.empty() && std::isspace(static_cast<unsigned char>(s.back()))) {
        s.remove_suffix(1);
    }
    return s;
}

/// Parses an IBus engine name (`"smartkey"` or `"smartkey:<lang>"`) into a
/// lowercase `PackTier::Data` language tag. Explicitly rejects `"vi"` (ImeBridge)
/// and non-ASCII/malformed tags, returning an empty string.
inline std::string extractEngineLang(std::string_view engineName) {
    engineName = trimAscii(engineName);
    if (engineName.empty()) {
        return {};
    }
    if (engineName == "smartkey") {
        return "en";
    }
    constexpr std::string_view kPrefix = "smartkey:";
    if (!engineName.starts_with(kPrefix)) {
        return {};
    }
    std::string lang = toAsciiLower(engineName.substr(kPrefix.size()));
    if (lang.empty() || lang.size() > 16 || lang == "vi") {
        return {};
    }
    for (unsigned char ch : lang) {
        const bool ok = (ch >= 'a' && ch <= 'z') || (ch >= '0' && ch <= '9') ||
                        ch == '_' || ch == '-';
        if (!ok) {
            return {};
        }
    }
    return lang;
}

inline std::string displayLanguageName(std::string_view lang) {
    const std::string lower = toAsciiLower(lang);
    if (lower == "en") {
        return "English (SmartKey)";
    }
    if (lower == "es") {
        return "Spanish (SmartKey)";
    }
    if (lower == "fr") {
        return "French (SmartKey)";
    }
    if (lower == "de") {
        return "German (SmartKey)";
    }
    if (lower == "pt") {
        return "Portuguese (SmartKey)";
    }
    if (lower == "it") {
        return "Italian (SmartKey)";
    }
    if (lower == "nl") {
        return "Dutch (SmartKey)";
    }
    if (lower == "pl") {
        return "Polish (SmartKey)";
    }
    return toAsciiUpper(lower) + " (SmartKey)";
}

inline std::string xmlEscape(std::string_view s) {
    std::string out;
    out.reserve(s.size());
    for (char ch : s) {
        switch (ch) {
        case '&':
            out.append("&amp;");
            break;
        case '<':
            out.append("&lt;");
            break;
        case '>':
            out.append("&gt;");
            break;
        case '"':
            out.append("&quot;");
            break;
        case '\'':
            out.append("&apos;");
            break;
        default:
            out.push_back(ch);
            break;
        }
    }
    return out;
}

/// Formats `<engines>...</engines>` XML for `ibus-engine-smartkey --xml`,
/// skipping `"vi"` or invalid language tags defensively.
inline std::string formatEnginesXml(const std::vector<std::string> &langs,
                                    std::string_view version) {
    std::vector<std::string> filtered;
    for (const auto &raw : langs) {
        std::string lang = toAsciiLower(trimAscii(raw));
        if (lang.empty() || lang == "vi") {
            continue;
        }
        bool valid = true;
        for (unsigned char ch : lang) {
            if (!((ch >= 'a' && ch <= 'z') || (ch >= '0' && ch <= '9') ||
                  ch == '_' || ch == '-')) {
                valid = false;
                break;
            }
        }
        if (!valid) {
            continue;
        }
        if (std::find(filtered.begin(), filtered.end(), lang) == filtered.end()) {
            filtered.push_back(std::move(lang));
        }
    }
    if (filtered.empty()) {
        filtered.emplace_back("en");
    }

    std::string out = "<engines>\n";
    for (const auto &lang : filtered) {
        const std::string name = "smartkey:" + lang;
        const std::string longname = displayLanguageName(lang);
        const std::string desc =
            "SmartKey on-device autocorrect (" + lang + ")";
        const std::string symbol = toAsciiUpper(lang);

        out.append("    <engine>\n");
        out.append("        <name>").append(xmlEscape(name)).append("</name>\n");
        out.append("        <language>").append(xmlEscape(lang)).append("</language>\n");
        out.append("        <license>GPL-3.0-or-later</license>\n");
        out.append("        <author>segfawlt</author>\n");
        out.append("        <layout>default</layout>\n");
        out.append("        <longname>").append(xmlEscape(longname)).append("</longname>\n");
        out.append("        <description>").append(xmlEscape(desc)).append("</description>\n");
        out.append("        <symbol>").append(xmlEscape(symbol)).append("</symbol>\n");
        out.append("        <icon>input-keyboard</icon>\n");
        out.append("        <setup>")
            .append(xmlEscape("smartkey setup"))
            .append("</setup>\n");
        if (!version.empty()) {
            out.append("        <version>").append(xmlEscape(version)).append("</version>\n");
        }
        out.append("        <rank>50</rank>\n");
        out.append("    </engine>\n");
    }
    out.append("</engines>\n");
    return out;
}

/// Normalizes IBus `focus_in_id` `client` strings so generic toolkit/shell
/// markers (`"gnome-shell"`, `"wayland"`, `"gtk4-im"`) map to `""` (allowing
/// `unknown_app_policy` to govern) while real app IDs (`"gtk4-im:org.gnome.TextEditor"`)
/// preserve their app identifier.
inline std::string extractClientAppName(std::string_view rawClient) {
    rawClient = trimAscii(rawClient);
    if (rawClient.empty()) {
        return {};
    }

    static constexpr std::array<std::string_view, 10> kPrefixes = {
        "wayland:", "x11:",     "xim:",    "gtk-im:", "gtk3-im:",
        "gtk4-im:", "qt-im:",   "qt5-im:", "qt6-im:", "ibus:",
    };

    const std::string lowerFull = toAsciiLower(rawClient);
    std::string_view stripped = rawClient;
    for (const auto prefix : kPrefixes) {
        if (std::string_view(lowerFull).starts_with(prefix)) {
            stripped = trimAscii(rawClient.substr(prefix.size()));
            break;
        }
    }

    const std::string lower = toAsciiLower(stripped);
    if (lower.empty()) {
        return {};
    }

    static constexpr std::array<std::string_view, 17> kGenericClients = {
        "fake",    "wayland", "gnome-shell", "xim",    "gtk",     "gtk3",
        "gtk4",    "gtk-im",  "gtk3-im",     "gtk4-im", "qt",     "qt5",
        "qt6",     "qt-im",   "qt5-im",      "qt6-im", "ibus",
    };
    for (const auto marker : kGenericClients) {
        if (lower == marker) {
            return {};
        }
    }

    return std::string(stripped);
}

/// Returns true when IBus `set_content_type(purpose, hints)` indicates a field
/// where autocorrect must stay completely hands-off.
inline bool isBypassContentType(uint32_t purpose, uint32_t hints) {
    switch (purpose) {
    case IBUS_INPUT_PURPOSE_PASSWORD:
    case IBUS_INPUT_PURPOSE_PIN:
    case IBUS_INPUT_PURPOSE_URL:
    case IBUS_INPUT_PURPOSE_EMAIL:
    case IBUS_INPUT_PURPOSE_NUMBER:
    case IBUS_INPUT_PURPOSE_DIGITS:
    case IBUS_INPUT_PURPOSE_PHONE:
    case IBUS_INPUT_PURPOSE_TERMINAL:
        return true;
    default:
        break;
    }

    if ((hints & IBUS_INPUT_HINT_NO_SPELLCHECK) != 0) {
        return true;
    }
    if ((hints & IBUS_INPUT_HINT_PRIVATE) != 0) {
        return true;
    }
    return false;
}

inline bool isIBusModifierKeyval(uint32_t keyval) {
    switch (keyval) {
    case IBUS_KEY_Shift_L:
    case IBUS_KEY_Shift_R:
    case IBUS_KEY_Control_L:
    case IBUS_KEY_Control_R:
    case IBUS_KEY_Caps_Lock:
    case IBUS_KEY_Shift_Lock:
    case IBUS_KEY_Meta_L:
    case IBUS_KEY_Meta_R:
    case IBUS_KEY_Alt_L:
    case IBUS_KEY_Alt_R:
    case IBUS_KEY_Super_L:
    case IBUS_KEY_Super_R:
    case IBUS_KEY_Hyper_L:
    case IBUS_KEY_Hyper_R:
    case IBUS_KEY_ISO_Lock:
    case IBUS_KEY_ISO_Level2_Latch:
    case IBUS_KEY_ISO_Level3_Shift:
    case IBUS_KEY_ISO_Level3_Latch:
    case IBUS_KEY_ISO_Level3_Lock:
    case IBUS_KEY_ISO_Level5_Shift:
    case IBUS_KEY_ISO_Level5_Latch:
    case IBUS_KEY_ISO_Level5_Lock:
    case IBUS_KEY_Num_Lock:
    case IBUS_KEY_Scroll_Lock:
    case IBUS_KEY_Mode_switch:
        return true;
    default:
        return false;
    }
}

inline bool isIBusNavOrDeleteKeyval(uint32_t keyval) {
    switch (keyval) {
    case IBUS_KEY_Home:
    case IBUS_KEY_Left:
    case IBUS_KEY_Up:
    case IBUS_KEY_Right:
    case IBUS_KEY_Down:
    case IBUS_KEY_Prior:
    case IBUS_KEY_Next:
    case IBUS_KEY_End:
    case IBUS_KEY_Begin:
    case IBUS_KEY_Delete:
    case IBUS_KEY_Insert:
    case IBUS_KEY_Escape:
    case IBUS_KEY_KP_Home:
    case IBUS_KEY_KP_Left:
    case IBUS_KEY_KP_Up:
    case IBUS_KEY_KP_Right:
    case IBUS_KEY_KP_Down:
    case IBUS_KEY_KP_Prior:
    case IBUS_KEY_KP_Next:
    case IBUS_KEY_KP_End:
    case IBUS_KEY_KP_Begin:
    case IBUS_KEY_KP_Insert:
    case IBUS_KEY_KP_Delete:
        return true;
    default:
        return false;
    }
}

inline bool decodeIBusKeyEvent(uint32_t keyval, uint32_t state,
                               bool &isShortcutReset, uint8_t &keyKind,
                               uint32_t &codepoint) {
    isShortcutReset = false;
    keyKind = kKeyChar;
    codepoint = 0;

    if ((state & IBUS_RELEASE_MASK) != 0 || isIBusModifierKeyval(keyval)) {
        return false;
    }

    const bool hasCtrl = (state & IBUS_CONTROL_MASK) != 0;
    const bool hasAltOrSuper =
        (state & (IBUS_MOD1_MASK | IBUS_SUPER_MASK | IBUS_HYPER_MASK |
                  IBUS_META_MASK)) != 0;

    if (keyval == IBUS_KEY_BackSpace && hasCtrl && !hasAltOrSuper) {
        keyKind = kKeyCtrlBackSpace;
        return true;
    }
    if (hasCtrl || hasAltOrSuper) {
        isShortcutReset = true;
        return true;
    }
    if (keyval == IBUS_KEY_BackSpace) {
        keyKind = kKeyBackSpace;
        return true;
    }
    if (keyval == IBUS_KEY_Return || keyval == IBUS_KEY_KP_Enter ||
        keyval == IBUS_KEY_ISO_Enter) {
        keyKind = kKeyEnter;
        return true;
    }
    if (keyval == IBUS_KEY_Tab || keyval == IBUS_KEY_ISO_Left_Tab ||
        keyval == IBUS_KEY_KP_Tab) {
        keyKind = kKeyTab;
        return true;
    }
    if (keyval == IBUS_KEY_KP_Space) {
        keyKind = kKeyChar;
        codepoint = ' ';
        return true;
    }
    if (isIBusNavOrDeleteKeyval(keyval)) {
        keyKind = kKeyNavOrClick;
        return true;
    }

    const uint32_t cp = ibus_keyval_to_unicode(keyval);
    if (cp < 0x20 || cp == 0x7F) {
        return false;
    }
    keyKind = kKeyChar;
    codepoint = cp;
    return true;
}

inline std::size_t stepUtf8Codepoint(std::string_view text, std::size_t idx) {
    if (idx >= text.size()) {
        return text.size();
    }
    const unsigned char b0 = static_cast<unsigned char>(text[idx]);
    std::size_t len = 1;
    if (b0 < 0x80) {
        len = 1;
    } else if ((b0 & 0xE0) == 0xC0) {
        len = 2;
    } else if ((b0 & 0xF0) == 0xE0) {
        len = 3;
    } else if ((b0 & 0xF8) == 0xF0) {
        len = 4;
    }
    if (idx + len > text.size()) {
        return text.size();
    }
    for (std::size_t j = 1; j < len; ++j) {
        if ((static_cast<unsigned char>(text[idx + j]) & 0xC0) != 0x80) {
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

inline uint32_t countUtf8Chars(std::string_view text) {
    uint32_t count = 0;
    std::size_t idx = 0;
    while (idx < text.size()) {
        idx = stepUtf8Codepoint(text, idx);
        ++count;
    }
    return count;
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

inline bool hasPrecedingWordChar(std::string_view textUtf8,
                                 uint32_t cursorChars, uint32_t deleteChars) {
    if (deleteChars == 0 || cursorChars <= deleteChars ||
        cursorChars > 16384) {
        return false;
    }
    const uint32_t precedingCharIdx = cursorChars - deleteChars - 1;
    std::size_t byteIdx = 0;
    for (uint32_t cp = 0; cp < precedingCharIdx; ++cp) {
        if (byteIdx >= textUtf8.size()) {
            return false;
        }
        byteIdx = stepUtf8Codepoint(textUtf8, byteIdx);
    }
    if (byteIdx >= textUtf8.size()) {
        return false;
    }
    std::size_t nextIdx = byteIdx;
    const uint32_t prevCp = decodeUtf8Codepoint(textUtf8, byteIdx, nextIdx);
    return isUnicodeWordCodepoint(prevCp);
}

enum class DeleteCheckVerdict : uint8_t {
    NoCheck,
    StalePreCommit,
    Stale,
    Confirmed,
    DroppedDeletion,
};

struct SurroundingDeleteTracker {
    static constexpr uint32_t kPrefixTailCap = 16;
    static constexpr uint32_t kMaxUnansweredDeletes = 3;

    struct PendingDeleteCheck {
        bool active = false;
        bool atBufferStart = false;
        uint32_t preCursorChars = 0;
        uint32_t delStartCp = 0;
        uint32_t deleteChars = 0;
        uint32_t prefixTailChars = 0;
        uint32_t insertedChars = 0;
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
            prefixTailChars = 0;
            insertedChars = 0;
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
    uint32_t unansweredDeletes = 0;
    PendingDeleteCheck pendingCheck_{};

    bool isUntrusted() const { return surroundingUntrusted; }

    bool canIssueDelete() const {
        return !surroundingUntrusted &&
               unansweredDeletes < kMaxUnansweredDeletes;
    }

    void markClientMutated() {
        surroundingSynced = false;
        pendingCheck_.clear();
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
    }

    void recordPendingDelete(std::string_view preText, uint32_t preCursorChars,
                             uint32_t deleteChars,
                             std::string_view insertedUtf8,
                             bool preSurroundingValid) {
        if (awaitingUpdateSinceDelete) {
            ++unansweredDeletes;
            if (unansweredDeletes >= kMaxUnansweredDeletes) {
                surroundingUntrusted = true;
            }
        }
        surroundingSynced = false;
        awaitingUpdateSinceDelete = (deleteChars > 0);
        pendingCheck_.clear();
        if (!preSurroundingValid || deleteChars == 0 || insertedUtf8.empty() ||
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

    DeleteCheckVerdict onSurroundingUpdate(std::string_view text,
                                             uint32_t cursorChars,
                                             uint32_t anchorChars) {
        if (!pendingCheck_.active) {
            awaitingUpdateSinceDelete = false;
            unansweredDeletes = 0;
            surroundingSynced = true;
            return DeleteCheckVerdict::NoCheck;
        }
        if (cursorChars > 16384) {
            pendingCheck_.clear();
            awaitingUpdateSinceDelete = false;
            unansweredDeletes = 0;
            return DeleteCheckVerdict::Stale;
        }
        std::size_t cursorByte = 0;
        for (uint32_t cp = 0; cp < cursorChars; ++cp) {
            if (cursorByte >= text.size()) {
                pendingCheck_.clear();
                awaitingUpdateSinceDelete = false;
                unansweredDeletes = 0;
                return DeleteCheckVerdict::Stale;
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
        awaitingUpdateSinceDelete = false;
        unansweredDeletes = 0;
        surroundingSynced = true;
        return DeleteCheckVerdict::Stale;
    }
};

struct ToggleShortcut {
    bool enabled = false;
    uint32_t keyval = 0;
    uint32_t requiredMods = 0;

    static constexpr uint32_t kRelevantModMask =
        IBUS_CONTROL_MASK | IBUS_MOD1_MASK | IBUS_SHIFT_MASK |
        IBUS_SUPER_MASK | IBUS_HYPER_MASK | IBUS_META_MASK;

    static ToggleShortcut parse(std::string_view spec) {
        ToggleShortcut sc;
        spec = trimAscii(spec);
        if (spec.empty()) {
            return sc;
        }
        std::size_t pos = 0;
        std::string keyToken;
        while (pos < spec.size()) {
            const std::size_t plus = spec.find('+', pos);
            const std::string_view part =
                trimAscii(plus == std::string_view::npos
                              ? spec.substr(pos)
                              : spec.substr(pos, plus - pos));
            pos = (plus == std::string_view::npos) ? spec.size() : plus + 1;
            if (part.empty()) {
                continue;
            }
            const std::string lower = toAsciiLower(part);
            if (lower == "ctrl" || lower == "control") {
                sc.requiredMods |= IBUS_CONTROL_MASK;
            } else if (lower == "alt" || lower == "mod1") {
                sc.requiredMods |= IBUS_MOD1_MASK;
            } else if (lower == "shift") {
                sc.requiredMods |= IBUS_SHIFT_MASK;
            } else if (lower == "super" || lower == "meta") {
                sc.requiredMods |= IBUS_SUPER_MASK;
            } else {
                keyToken = std::string(part);
            }
        }
        if (keyToken.empty()) {
            return {};
        }
        guint parsed = ibus_keyval_from_name(keyToken.c_str());
        if (parsed == IBUS_KEY_VoidSymbol || parsed == 0) {
            if (keyToken.size() == 1) {
                parsed = ibus_unicode_to_keyval(
                    static_cast<gunichar>(static_cast<unsigned char>(
                        std::tolower(static_cast<unsigned char>(keyToken[0])))));
            }
        }
        if (parsed == IBUS_KEY_VoidSymbol || parsed == 0) {
            return {};
        }
        sc.enabled = true;
        sc.keyval = parsed;
        return sc;
    }

    bool matches(uint32_t kv, uint32_t state) const {
        if (!enabled || (state & IBUS_RELEASE_MASK) != 0) {
            return false;
        }
        const uint32_t mods = state & kRelevantModMask;
        if (mods != requiredMods) {
            return false;
        }
        if (kv == keyval) {
            return true;
        }
        const gunichar uKv = ibus_keyval_to_unicode(kv);
        const gunichar uTarget = ibus_keyval_to_unicode(keyval);
        if (uKv == 0 || uTarget == 0) {
            return false;
        }
        const uint32_t lowerKv =
            ibus_unicode_to_keyval(g_unichar_tolower(uKv));
        const uint32_t lowerTarget =
            ibus_unicode_to_keyval(g_unichar_tolower(uTarget));
        return lowerKv != 0 && lowerKv == lowerTarget;
    }
};

} // namespace ibus::smartkey
