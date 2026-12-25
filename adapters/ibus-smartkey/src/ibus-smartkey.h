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
#include <cstdint>
#include <string>
#include <string_view>
#include <vector>

#include <ibus.h>

#include "smartkey_utf8.h"
#include "surrounding_sync.h"

namespace ibus::smartkey {

using ::smartkey::common::countUtf8Chars;
using ::smartkey::common::decodeUtf8Codepoint;
using ::smartkey::common::DeleteCheckVerdict;
using ::smartkey::common::encodeUtf8;
using ::smartkey::common::hasPrecedingWordChar;
using ::smartkey::common::isUnicodeWordCodepoint;
using ::smartkey::common::stepUtf8Codepoint;
using ::smartkey::common::SurroundingDeleteTracker;
using ::smartkey::common::SurroundingSyncTracker;

// Must match `SMARTKEY_KEY_*` in `crates/smartkey-ffi/include/smartkey.h`.
inline constexpr uint8_t kKeyChar = 0;
inline constexpr uint8_t kKeyBackSpace = 1;
inline constexpr uint8_t kKeyCtrlBackSpace = 2;
inline constexpr uint8_t kKeyEnter = 3;
inline constexpr uint8_t kKeyTab = 4;
inline constexpr uint8_t kKeyNavOrClick = 5;

// Must match `SMARTKEY_FIELD_HINT_*` in `crates/smartkey-ffi/include/smartkey.h`.
inline constexpr uint32_t kFieldHintNone = 0u;
inline constexpr uint32_t kFieldHintPassword = (1u << 0);
inline constexpr uint32_t kFieldHintPin = (1u << 1);
inline constexpr uint32_t kFieldHintEmail = (1u << 4);
inline constexpr uint32_t kFieldHintUrl = (1u << 5);
inline constexpr uint32_t kFieldHintTerminal = (1u << 7);
inline constexpr uint32_t kFieldHintNoSpellcheck = (1u << 9);
inline constexpr uint32_t kFieldHintPersonalName = (1u << 13);
inline constexpr uint32_t kFieldHintNumber = (1u << 15);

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

inline uint32_t contentTypeToFieldHints(uint32_t purpose, uint32_t hints) {
    uint32_t out = kFieldHintNone;
    switch (purpose) {
    case IBUS_INPUT_PURPOSE_PASSWORD:
        out |= kFieldHintPassword;
        break;
    case IBUS_INPUT_PURPOSE_PIN:
        out |= kFieldHintPin;
        break;
    case IBUS_INPUT_PURPOSE_URL:
        out |= kFieldHintUrl;
        break;
    case IBUS_INPUT_PURPOSE_EMAIL:
        out |= kFieldHintEmail;
        break;
    case IBUS_INPUT_PURPOSE_NAME:
        out |= kFieldHintPersonalName;
        break;
    case IBUS_INPUT_PURPOSE_NUMBER:
    case IBUS_INPUT_PURPOSE_DIGITS:
    case IBUS_INPUT_PURPOSE_PHONE:
        out |= kFieldHintNumber;
        break;
    case IBUS_INPUT_PURPOSE_TERMINAL:
        out |= kFieldHintTerminal;
        break;
    default:
        break;
    }

    if ((hints & IBUS_INPUT_HINT_NO_SPELLCHECK) != 0) {
        out |= kFieldHintNoSpellcheck;
    }
    if ((hints & IBUS_INPUT_HINT_PRIVATE) != 0) {
        out |= kFieldHintPassword;
    }
    return out;
}

/// Returns true when IBus `set_content_type(purpose, hints)` indicates a field
/// where autocorrect must stay completely hands-off.
inline bool isBypassContentType(uint32_t purpose, uint32_t hints) {
    return contentTypeToFieldHints(purpose, hints) != kFieldHintNone;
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
