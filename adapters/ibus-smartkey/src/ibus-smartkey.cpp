/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 *
 * Native IBus engine adapter (`ibus-engine-smartkey`) for Latin-script
 * `PackTier::Data` languages (`en`, `es`, `fr`, ...) on GNOME / Wayland / X11.
 */

#include "smartkey.h"
#include "ibus-smartkey.h"

static_assert(ibus::smartkey::kFieldHintNone == SMARTKEY_FIELD_HINT_NONE);
static_assert(ibus::smartkey::kFieldHintPassword == SMARTKEY_FIELD_HINT_PASSWORD);
static_assert(ibus::smartkey::kFieldHintPin == SMARTKEY_FIELD_HINT_PIN);
static_assert(ibus::smartkey::kFieldHintEmail == SMARTKEY_FIELD_HINT_EMAIL);
static_assert(ibus::smartkey::kFieldHintUrl == SMARTKEY_FIELD_HINT_URL);
static_assert(ibus::smartkey::kFieldHintTerminal == SMARTKEY_FIELD_HINT_TERMINAL);
static_assert(ibus::smartkey::kFieldHintNoSpellcheck == SMARTKEY_FIELD_HINT_NO_SPELLCHECK);
static_assert(ibus::smartkey::kFieldHintPersonalName == SMARTKEY_FIELD_HINT_PERSONAL_NAME);
static_assert(ibus::smartkey::kFieldHintNumber == SMARTKEY_FIELD_HINT_NUMBER);

#include <chrono>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <gio/gio.h>
#include <ibus.h>
#include <iostream>
#include <limits>
#include <memory>
#include <sstream>
#include <string>
#include <string_view>
#include <sys/types.h>
#include <unistd.h>
#include <utility>
#include <vector>

namespace {

uint64_t monotonicNowMs() {
    using namespace std::chrono;
    return static_cast<uint64_t>(
        duration_cast<milliseconds>(steady_clock::now().time_since_epoch())
            .count());
}

std::filesystem::path resolveConfigDir() {
    if (char *resolved = smartkey_resolve_xdg_dir(SMARTKEY_XDG_CONFIG, true);
        resolved != nullptr) {
        std::filesystem::path out(resolved);
        smartkey_string_free(resolved);
        return out;
    }
    return {};
}

std::filesystem::path resolveUserDataDir() {
    if (char *resolved = smartkey_resolve_xdg_dir(SMARTKEY_XDG_DATA, false);
        resolved != nullptr) {
        std::filesystem::path out(resolved);
        smartkey_string_free(resolved);
        return out;
    }
    return {};
}

std::filesystem::path resolveStateLogDir() {
    if (char *resolved = smartkey_resolve_xdg_dir(SMARTKEY_XDG_STATE, true);
        resolved != nullptr) {
        std::filesystem::path out(resolved);
        smartkey_string_free(resolved);
        if (!out.empty()) {
            return out / "logs";
        }
    }
    return {};
}

std::vector<std::filesystem::path> buildDictSearchDirList() {
    std::vector<std::filesystem::path> dirs;
    auto pushUnique = [&dirs](const std::filesystem::path &p) {
        if (!p.empty() &&
            std::find(dirs.begin(), dirs.end(), p) == dirs.end()) {
            dirs.push_back(p);
        }
    };

    if (const char *overrideDir = std::getenv("SMARTKEY_DICT_DIR");
        overrideDir != nullptr && overrideDir[0] != '\0') {
        pushUnique(std::filesystem::path(overrideDir));
    }

    if (const auto userDataDir = resolveUserDataDir(); !userDataDir.empty()) {
        pushUnique(userDataDir / "dicts");
    }

    if (const char *xdgDirs = std::getenv("XDG_DATA_DIRS");
        xdgDirs != nullptr && xdgDirs[0] != '\0') {
        std::stringstream ss(xdgDirs);
        std::string seg;
        while (std::getline(ss, seg, ':')) {
            if (!seg.empty()) {
                pushUnique(std::filesystem::path(seg) / "smartkey" / "dicts");
            }
        }
    }

    pushUnique("/usr/local/share/smartkey/dicts");
    pushUnique("/usr/share/smartkey/dicts");
    return dirs;
}

std::string joinPaths(const std::vector<std::filesystem::path> &dirs) {
    std::string out;
    for (std::size_t i = 0; i < dirs.size(); ++i) {
        if (i > 0) {
            out.push_back(':');
        }
        out.append(dirs[i].string());
    }
    return out;
}

ibus::smartkey::ToggleShortcut loadToggleShortcut() {
    if (const char *envSpec = std::getenv("SMARTKEY_IBUS_TOGGLE_KEY");
        envSpec != nullptr && envSpec[0] != '\0') {
        return ibus::smartkey::ToggleShortcut::parse(envSpec);
    }
    const auto cfgDir = resolveConfigDir();
    if (cfgDir.empty()) {
        return {};
    }
    const std::filesystem::path confPath = cfgDir / "ibus.conf";
    std::ifstream in(confPath);
    if (!in.is_open()) {
        return {};
    }
    std::string line;
    while (std::getline(in, line)) {
        const std::string_view trimmed = ibus::smartkey::trimAscii(line);
        if (trimmed.empty() || trimmed.front() == '#' ||
            trimmed.front() == ';') {
            continue;
        }
        const std::size_t eq = trimmed.find('=');
        if (eq == std::string_view::npos) {
            continue;
        }
        const std::string_view key =
            ibus::smartkey::trimAscii(trimmed.substr(0, eq));
        std::string_view val =
            ibus::smartkey::trimAscii(trimmed.substr(eq + 1));
        if (val.size() >= 2 &&
            ((val.front() == '"' && val.back() == '"') ||
             (val.front() == '\'' && val.back() == '\''))) {
            val = val.substr(1, val.size() - 2);
        }
        if (ibus::smartkey::toAsciiLower(key) == "togglekey") {
            return ibus::smartkey::ToggleShortcut::parse(val);
        }
    }
    return {};
}

#ifndef SMARTKEY_IBUS_NO_MAIN
std::vector<std::string> collectDataLangs(const SmartKeyEngineHandle *engine) {
    std::vector<std::string> langs;
    if (engine != nullptr) {
        char buf[1024]{};
        smartkey_engine_get_data_langs(engine, buf, sizeof(buf));
        std::stringstream ss(buf);
        std::string lang;
        while (std::getline(ss, lang, '\n')) {
            lang = ibus::smartkey::toAsciiLower(ibus::smartkey::trimAscii(lang));
            if (!lang.empty() && lang != "vi" &&
                std::find(langs.begin(), langs.end(), lang) == langs.end()) {
                langs.push_back(std::move(lang));
            }
        }
    }
    if (langs.empty()) {
        langs.emplace_back("en");
    }
    return langs;
}
#endif

} // namespace

// ---------------------------------------------------------------------------
// Runtime singleton & GObject engine declaration
// ---------------------------------------------------------------------------

struct _SmartKeyIBusEngine;
using SmartKeyIBusEngine = struct _SmartKeyIBusEngine;

struct SmartKeyIBusRuntime {
    SmartKeyEngineHandle *engine = nullptr;
    ibus::smartkey::ToggleShortcut toggleShortcut{};
    std::vector<GFileMonitor *> dictMonitors;
    guint dictReloadTimerId = 0;
    guint dbusNameId = 0;
    guint dbusRegId = 0;
    GDBusNodeInfo *introspectionData = nullptr;
    GDBusConnection *dbusConn = nullptr;
    std::vector<SmartKeyIBusEngine *> activeEngines;

    static SmartKeyIBusRuntime &instance();

    bool init(bool registerDbusReload, GDBusConnection *existingConn = nullptr);
    void shutdown();
    void registerEngine(SmartKeyIBusEngine *eng);
    void unregisterEngine(SmartKeyIBusEngine *eng);
    void reloadAll();
};

namespace {

constexpr const gchar kReloadIntrospectionXml[] =
    "<node>"
    "  <interface name='org.smartkey.IBus1'>"
    "    <method name='Reload'>"
    "      <arg type='b' name='ok' direction='out'/>"
    "    </method>"
    "  </interface>"
    "</node>";

struct EngineCppState {
    SmartKeySessionHandle *session = nullptr;
    std::string lang = "en";
    bool langSupported = true;
    std::string appName;
    uint32_t clientCapabilities = 0;
    uint32_t inputPurpose = IBUS_INPUT_PURPOSE_FREE_FORM;
    uint32_t inputHints = IBUS_INPUT_HINT_NONE;
    uint8_t effectiveProfile = SMARTKEY_PROFILE_BYPASS;
    uint8_t lastLoggedProfile = 0xFF;
    std::string lastLoggedReason;
    bool selfCommitting = false;
    uint64_t selfReplaceGuardUntilMs = 0;
    bool hasFreshSurrounding = false;
    std::string surroundingUtf8;
    uint32_t cursorPos = 0;
    uint32_t anchorPos = 0;
    ibus::smartkey::SurroundingDeleteTracker deleteTracker{};
    IBusPropList *propList = nullptr;
    IBusProperty *toggleProp = nullptr;
};

struct ScopedSelfCommit {
    EngineCppState *st;
    explicit ScopedSelfCommit(EngineCppState *s) : st(s) {
        if (st != nullptr) {
            st->selfCommitting = true;
        }
    }
    ~ScopedSelfCommit() {
        if (st != nullptr) {
            st->selfCommitting = false;
        }
    }
    ScopedSelfCommit(const ScopedSelfCommit &) = delete;
    ScopedSelfCommit &operator=(const ScopedSelfCommit &) = delete;
};

} // namespace

#define SMARTKEY_TYPE_IBUS_ENGINE (smartkey_ibus_engine_get_type())
#define SMARTKEY_IBUS_ENGINE(obj)                                              \
    (G_TYPE_CHECK_INSTANCE_CAST((obj), SMARTKEY_TYPE_IBUS_ENGINE,              \
                                SmartKeyIBusEngine))

GType smartkey_ibus_engine_get_type(void);

struct _SmartKeyIBusEngine {
    IBusEngine parent;
    EngineCppState *cpp;
};

struct _SmartKeyIBusEngineClass {
    IBusEngineClass parent_class;
};
using SmartKeyIBusEngineClass = struct _SmartKeyIBusEngineClass;

static void smartkey_ibus_engine_init(SmartKeyIBusEngine *self);
static void smartkey_ibus_engine_class_init(SmartKeyIBusEngineClass *klass);

G_DEFINE_TYPE(SmartKeyIBusEngine, smartkey_ibus_engine, IBUS_TYPE_ENGINE)

namespace {

void syncToggleProperty(SmartKeyIBusEngine *self, bool registerProps) {
    if (self == nullptr || self->cpp == nullptr || self->cpp->toggleProp == nullptr) {
        return;
    }
    auto &rt = SmartKeyIBusRuntime::instance();
    const bool enabled =
        rt.engine != nullptr && smartkey_engine_is_enabled(rt.engine);
    ibus_property_set_state(self->cpp->toggleProp,
                            enabled ? PROP_STATE_CHECKED : PROP_STATE_UNCHECKED);
    if (registerProps && self->cpp->propList != nullptr) {
        ibus_engine_register_properties(IBUS_ENGINE(self), self->cpp->propList);
    } else {
        ibus_engine_update_property(IBUS_ENGINE(self), self->cpp->toggleProp);
    }
}

void recomputeEffectiveProfile(SmartKeyIBusEngine *self) {
    if (self == nullptr || self->cpp == nullptr) {
        return;
    }
    EngineCppState *st = self->cpp;
    auto &rt = SmartKeyIBusRuntime::instance();

    uint8_t profile = SMARTKEY_PROFILE_BYPASS;
    const char *reason = "bypass";

    const uint32_t fieldHints =
        ibus::smartkey::contentTypeToFieldHints(st->inputPurpose, st->inputHints);
    if (!st->langSupported) {
        profile = SMARTKEY_PROFILE_BYPASS;
        reason = "unsupported-lang";
    } else if (fieldHints != SMARTKEY_FIELD_HINT_NONE) {
        profile = SMARTKEY_PROFILE_BYPASS;
        reason = "content-type";
    } else if ((st->clientCapabilities & IBUS_CAP_SURROUNDING_TEXT) == 0) {
        profile = SMARTKEY_PROFILE_BYPASS;
        reason = "no-surrounding-text";
    } else if (st->deleteTracker.isUntrusted()) {
        profile = SMARTKEY_PROFILE_BYPASS;
        reason = "untrusted-surrounding-text";
    } else if (rt.engine != nullptr) {
        const char *appPtr = st->appName.empty() ? nullptr : st->appName.c_str();
        const char *clsReason = nullptr;
        profile = smartkey_engine_classify_field_and_app_with_reason(
            rt.engine, fieldHints, appPtr, nullptr, &clsReason);
        if (clsReason != nullptr) {
            reason = clsReason;
        }
    }

    const uint8_t prevProfile = st->effectiveProfile;
    st->effectiveProfile = profile;
    if (st->session != nullptr) {
        smartkey_session_set_profile(st->session, profile);
    }
    if (profile == SMARTKEY_PROFILE_BYPASS &&
        prevProfile != SMARTKEY_PROFILE_BYPASS && st->session != nullptr &&
        rt.engine != nullptr) {
        smartkey_session_reset(st->session, rt.engine);
    }

    if (rt.engine != nullptr &&
        (st->lastLoggedProfile != profile || st->lastLoggedReason != reason)) {
        st->lastLoggedProfile = profile;
        st->lastLoggedReason = reason;
        smartkey_engine_log_app_event(
            rt.engine, st->appName.empty() ? "ibus-unknown" : st->appName.c_str(),
            profile, reason);
    }
}

void syncEngineLanguageFromName(SmartKeyIBusEngine *self) {
    if (self == nullptr || self->cpp == nullptr) {
        return;
    }
    const gchar *rawName = ibus_engine_get_name(IBUS_ENGINE(self));
    const std::string lang =
        ibus::smartkey::extractEngineLang(rawName != nullptr ? rawName : "");
    if (lang.empty()) {
        self->cpp->lang.clear();
        self->cpp->langSupported = false;
    } else {
        self->cpp->lang = lang;
        self->cpp->langSupported = true;
        if (self->cpp->session != nullptr) {
            smartkey_session_set_lang(self->cpp->session, lang.c_str());
        }
    }
    recomputeEffectiveProfile(self);
}

void performToggleAutocorrect(SmartKeyIBusEngine *self) {
    auto &rt = SmartKeyIBusRuntime::instance();
    if (rt.engine == nullptr) {
        return;
    }
    bool newEnabled = false;
    if (!smartkey_engine_toggle_enabled(rt.engine, &newEnabled)) {
        return;
    }
    for (SmartKeyIBusEngine *eng : rt.activeEngines) {
        if (eng != nullptr && eng->cpp != nullptr) {
            if (eng->cpp->session != nullptr) {
                smartkey_session_reset(eng->cpp->session, rt.engine);
            }
            syncToggleProperty(eng, false);
        }
    }
    if (self != nullptr) {
        syncToggleProperty(self, false);
    }
}

// ---------------------------------------------------------------------------
// IBusEngine virtual method overrides
// ---------------------------------------------------------------------------

struct EngineRefGuard {
    gpointer obj;

    explicit EngineRefGuard(IBusEngine *engine)
        : obj(engine != nullptr ? g_object_ref(engine) : nullptr) {}
    ~EngineRefGuard() {
        if (obj != nullptr) {
            g_object_unref(obj);
        }
    }
    EngineRefGuard(const EngineRefGuard &) = delete;
    EngineRefGuard &operator=(const EngineRefGuard &) = delete;
};

void smartkey_ibus_engine_enable(IBusEngine *engine) {
    EngineRefGuard guard(engine);
    auto *parentClass =
        IBUS_ENGINE_CLASS(smartkey_ibus_engine_parent_class);
    if (parentClass->enable != nullptr) {
        parentClass->enable(engine);
    }
    auto *self = SMARTKEY_IBUS_ENGINE(engine);
    syncEngineLanguageFromName(self);
    ibus_engine_get_surrounding_text(engine, nullptr, nullptr, nullptr);
    syncToggleProperty(self, true);
}

void smartkey_ibus_engine_disable(IBusEngine *engine) {
    EngineRefGuard guard(engine);
    auto *self = SMARTKEY_IBUS_ENGINE(engine);
    auto &rt = SmartKeyIBusRuntime::instance();
    if (self->cpp != nullptr) {
        if (self->cpp->session != nullptr && rt.engine != nullptr) {
            smartkey_session_reset_for_lang_switch(self->cpp->session,
                                                   rt.engine);
        }
        self->cpp->deleteTracker.resetTrust();
        self->cpp->hasFreshSurrounding = false;
        self->cpp->surroundingUtf8.clear();
        self->cpp->cursorPos = 0;
        self->cpp->anchorPos = 0;
    }
    if (rt.engine != nullptr) {
        smartkey_engine_flush_now(rt.engine);
    }
    auto *parentClass =
        IBUS_ENGINE_CLASS(smartkey_ibus_engine_parent_class);
    if (parentClass->disable != nullptr) {
        parentClass->disable(engine);
    }
}

void handleFocusIn(IBusEngine *engine, const gchar *client) {
    EngineRefGuard guard(engine);
    auto *self = SMARTKEY_IBUS_ENGINE(engine);
    if (self->cpp == nullptr) {
        return;
    }
    auto &rt = SmartKeyIBusRuntime::instance();
    self->cpp->appName =
        ibus::smartkey::extractClientAppName(client != nullptr ? client : "");
    if (self->cpp->session != nullptr) {
        smartkey_session_set_app(self->cpp->session,
                                 self->cpp->appName.empty()
                                     ? nullptr
                                     : self->cpp->appName.c_str());
    }
    syncEngineLanguageFromName(self);
    ibus_engine_get_surrounding_text(engine, nullptr, nullptr, nullptr);
    if (rt.engine != nullptr) {
        SmartKeySettings dummy{};
        smartkey_engine_get_settings(rt.engine, &dummy);
    }
    syncToggleProperty(self, true);
}

void handleFocusOut(IBusEngine *engine) {
    EngineRefGuard guard(engine);
    auto *self = SMARTKEY_IBUS_ENGINE(engine);
    auto &rt = SmartKeyIBusRuntime::instance();
    if (self->cpp != nullptr) {
        if (self->cpp->session != nullptr && rt.engine != nullptr) {
            SmartKeyAction unused{};
            smartkey_session_process_key(self->cpp->session, rt.engine,
                                         SMARTKEY_KEY_FOCUS_LOST, 0,
                                         monotonicNowMs(), &unused);
        }
        self->cpp->deleteTracker.resetTrust();
        self->cpp->hasFreshSurrounding = false;
        self->cpp->surroundingUtf8.clear();
        self->cpp->cursorPos = 0;
        self->cpp->anchorPos = 0;
        self->cpp->inputPurpose = IBUS_INPUT_PURPOSE_FREE_FORM;
        self->cpp->inputHints = IBUS_INPUT_HINT_NONE;
        self->cpp->selfReplaceGuardUntilMs = 0;
        recomputeEffectiveProfile(self);
    }
    if (rt.engine != nullptr) {
        smartkey_engine_flush_now(rt.engine);
    }
}

void smartkey_ibus_engine_focus_in(IBusEngine *engine) {
    EngineRefGuard guard(engine);
    auto *parentClass =
        IBUS_ENGINE_CLASS(smartkey_ibus_engine_parent_class);
    if (parentClass->focus_in != nullptr) {
        parentClass->focus_in(engine);
    }
    handleFocusIn(engine, nullptr);
}

void smartkey_ibus_engine_focus_in_id(IBusEngine *engine,
                                      const gchar *object_path,
                                      const gchar *client) {
    EngineRefGuard guard(engine);
    auto *parentClass =
        IBUS_ENGINE_CLASS(smartkey_ibus_engine_parent_class);
    if (parentClass->focus_in_id != nullptr) {
        parentClass->focus_in_id(engine, object_path, client);
    }
    handleFocusIn(engine, client);
}

void smartkey_ibus_engine_focus_out(IBusEngine *engine) {
    EngineRefGuard guard(engine);
    handleFocusOut(engine);
    auto *parentClass =
        IBUS_ENGINE_CLASS(smartkey_ibus_engine_parent_class);
    if (parentClass->focus_out != nullptr) {
        parentClass->focus_out(engine);
    }
}

void smartkey_ibus_engine_focus_out_id(IBusEngine *engine,
                                       const gchar *object_path) {
    EngineRefGuard guard(engine);
    handleFocusOut(engine);
    auto *parentClass =
        IBUS_ENGINE_CLASS(smartkey_ibus_engine_parent_class);
    if (parentClass->focus_out_id != nullptr) {
        parentClass->focus_out_id(engine, object_path);
    }
}

void smartkey_ibus_engine_reset(IBusEngine *engine) {
    EngineRefGuard guard(engine);
    auto *self = SMARTKEY_IBUS_ENGINE(engine);
    auto &rt = SmartKeyIBusRuntime::instance();
    if (self->cpp != nullptr) {
        const uint64_t nowMs = monotonicNowMs();
        const bool ignoreSelfReset =
            self->cpp->selfCommitting ||
            (self->cpp->selfReplaceGuardUntilMs != 0 &&
             nowMs <= self->cpp->selfReplaceGuardUntilMs);
        if (!ignoreSelfReset) {
            if (self->cpp->session != nullptr && rt.engine != nullptr) {
                smartkey_session_reset(self->cpp->session, rt.engine);
            }
            self->cpp->deleteTracker.reset();
        }
    }
    auto *parentClass =
        IBUS_ENGINE_CLASS(smartkey_ibus_engine_parent_class);
    if (parentClass->reset != nullptr) {
        parentClass->reset(engine);
    }
}

void smartkey_ibus_engine_set_capabilities(IBusEngine *engine, guint caps) {
    EngineRefGuard guard(engine);
    auto *parentClass =
        IBUS_ENGINE_CLASS(smartkey_ibus_engine_parent_class);
    if (parentClass->set_capabilities != nullptr) {
        parentClass->set_capabilities(engine, caps);
    }
    auto *self = SMARTKEY_IBUS_ENGINE(engine);
    if (self->cpp != nullptr) {
        self->cpp->clientCapabilities = caps;
        recomputeEffectiveProfile(self);
    }
}

void smartkey_ibus_engine_set_content_type(IBusEngine *engine, guint purpose,
                                           guint hints) {
    EngineRefGuard guard(engine);
    auto *parentClass =
        IBUS_ENGINE_CLASS(smartkey_ibus_engine_parent_class);
    if (parentClass->set_content_type != nullptr) {
        parentClass->set_content_type(engine, purpose, hints);
    }
    auto *self = SMARTKEY_IBUS_ENGINE(engine);
    if (self->cpp != nullptr) {
        self->cpp->inputPurpose = purpose;
        self->cpp->inputHints = hints;
        recomputeEffectiveProfile(self);
    }
}

void smartkey_ibus_engine_set_surrounding_text(IBusEngine *engine,
                                               IBusText *text, guint cursor_pos,
                                               guint anchor_pos) {
    EngineRefGuard guard(engine);
    auto *parentClass =
        IBUS_ENGINE_CLASS(smartkey_ibus_engine_parent_class);
    if (parentClass->set_surrounding_text != nullptr) {
        parentClass->set_surrounding_text(engine, text, cursor_pos, anchor_pos);
    }
    auto *self = SMARTKEY_IBUS_ENGINE(engine);
    if (self->cpp == nullptr || text == nullptr) {
        return;
    }
    auto &rt = SmartKeyIBusRuntime::instance();
    const gchar *rawText = ibus_text_get_text(text);
    const std::string textStr = (rawText != nullptr) ? rawText : "";

    self->cpp->surroundingUtf8 = textStr;
    self->cpp->cursorPos = cursor_pos;
    self->cpp->anchorPos = anchor_pos;
    self->cpp->hasFreshSurrounding = true;

    const auto verdict = self->cpp->deleteTracker.onSurroundingUpdate(
        textStr, cursor_pos, anchor_pos);
    switch (verdict) {
    case ibus::smartkey::DeleteCheckVerdict::DroppedDeletion:
        if (self->cpp->session != nullptr && rt.engine != nullptr) {
            SmartKeySessionSnapshot snap{};
            if (smartkey_session_debug_snapshot(self->cpp->session, &snap) &&
                snap.mode_utf8 != nullptr &&
                std::string_view(snap.mode_utf8) == "JustAutocorrected") {
                SmartKeyAction unused{};
                smartkey_session_process_key(self->cpp->session, rt.engine,
                                             SMARTKEY_KEY_NAV_OR_CLICK, 0,
                                             monotonicNowMs(), &unused);
            }
        }
        recomputeEffectiveProfile(self);
        return;
    case ibus::smartkey::DeleteCheckVerdict::NoCheck:
    case ibus::smartkey::DeleteCheckVerdict::StalePreCommit:
    case ibus::smartkey::DeleteCheckVerdict::Confirmed:
    case ibus::smartkey::DeleteCheckVerdict::Inconclusive:
        break;
    }

    if (!self->cpp->selfCommitting && cursor_pos == anchor_pos &&
        self->cpp->session != nullptr && rt.engine != nullptr) {
        smartkey_session_reconcile_surrounding(self->cpp->session, rt.engine,
                                               textStr.c_str(), cursor_pos,
                                               monotonicNowMs());
    }
}

void smartkey_ibus_engine_property_activate(IBusEngine *engine,
                                            const gchar *prop_name,
                                            guint prop_state) {
    (void)prop_state;
    auto *self = SMARTKEY_IBUS_ENGINE(engine);
    if (prop_name != nullptr &&
        std::string_view(prop_name) == "SmartKey.Toggle") {
        performToggleAutocorrect(self);
        return;
    }
    auto *parentClass =
        IBUS_ENGINE_CLASS(smartkey_ibus_engine_parent_class);
    if (parentClass->property_activate != nullptr) {
        parentClass->property_activate(engine, prop_name, prop_state);
    }
}

gboolean smartkey_ibus_engine_process_key_event(IBusEngine *engine,
                                                guint keyval, guint keycode,
                                                guint state) {
    (void)keycode;
    auto *self = SMARTKEY_IBUS_ENGINE(engine);
    auto &rt = SmartKeyIBusRuntime::instance();
    if (self->cpp == nullptr || rt.engine == nullptr) {
        return FALSE;
    }
    EngineCppState *st = self->cpp;

    if ((state & IBUS_RELEASE_MASK) != 0) {
        return FALSE;
    }

    if (rt.toggleShortcut.matches(keyval, state)) {
        performToggleAutocorrect(self);
        return TRUE;
    }

    if (!smartkey_engine_is_enabled(rt.engine) || !st->langSupported ||
        st->effectiveProfile == SMARTKEY_PROFILE_BYPASS ||
        st->session == nullptr) {
        return FALSE;
    }

    bool isShortcutReset = false;
    uint8_t keyKind = SMARTKEY_KEY_CHAR;
    uint32_t cp = 0;
    if (!ibus::smartkey::decodeIBusKeyEvent(keyval, state, isShortcutReset,
                                            keyKind, cp)) {
        return FALSE;
    }

    const uint64_t nowMs = monotonicNowMs();
    if (isShortcutReset) {
        SmartKeyAction unused{};
        smartkey_session_process_key(st->session, rt.engine,
                                     SMARTKEY_KEY_NAV_OR_CLICK, 0, nowMs,
                                     &unused);
        return FALSE;
    }

    SmartKeyAction action{};
    if (!smartkey_session_process_key(st->session, rt.engine, keyKind, cp,
                                      nowMs, &action)) {
        return FALSE;
    }

    if (action.kind != SMARTKEY_ACTION_REPLACE) {
        if (keyKind == SMARTKEY_KEY_CHAR || keyKind == SMARTKEY_KEY_BACKSPACE ||
            keyKind == SMARTKEY_KEY_CTRL_BACKSPACE) {
            st->deleteTracker.markClientMutated();
            st->hasFreshSurrounding = false;
        }
        return FALSE;
    }

    const std::string insertStr =
        (action.insert_utf8 != nullptr && action.insert_byte_len > 0)
            ? std::string(action.insert_utf8, action.insert_byte_len)
            : std::string{};

    // Pre-commit abort guards: must run BEFORE returning TRUE or committing
    // text so an unsupported client never ends up with `orig + replacement`.
    const bool hasCap =
        (st->clientCapabilities & IBUS_CAP_SURROUNDING_TEXT) != 0;
    const bool deleteFitsInt =
        action.delete_chars <=
        static_cast<uint32_t>(std::numeric_limits<gint>::max());
    const bool canDelete =
        hasCap && deleteFitsInt && st->deleteTracker.canIssueDelete();
    const bool midwordPrefix =
        action.delete_chars > 0 && deleteFitsInt && st->hasFreshSurrounding &&
        ibus::smartkey::hasPrecedingWordChar(st->surroundingUtf8, st->cursorPos,
                                             action.delete_chars);
    if ((action.delete_chars > 0 && !canDelete) || midwordPrefix) {
        SmartKeyAction unused{};
        smartkey_session_process_key(st->session, rt.engine,
                                     SMARTKEY_KEY_NAV_OR_CLICK, 0, nowMs,
                                     &unused);
        if (!canDelete) {
            recomputeEffectiveProfile(self);
        }
        return FALSE;
    }

    {
        ScopedSelfCommit guard(st);
        st->selfReplaceGuardUntilMs = nowMs + 150;
        if (action.delete_chars > 0) {
            st->deleteTracker.recordPendingDelete(
                st->surroundingUtf8, st->cursorPos, action.delete_chars,
                insertStr, st->hasFreshSurrounding);
            ibus_engine_delete_surrounding_text(
                engine, -static_cast<gint>(action.delete_chars),
                action.delete_chars);
            if (!st->deleteTracker.canIssueDelete()) {
                recomputeEffectiveProfile(self);
            }
        }
        if (!insertStr.empty()) {
            // `ibus_engine_commit_text` sinks the floating ref of `IBusText`.
            ibus_engine_commit_text(
                engine, ibus_text_new_from_string(insertStr.c_str()));
        }
    }
    st->hasFreshSurrounding = false;
    return TRUE;
}

void smartkey_ibus_engine_dispose_impl(GObject *obj) {
    auto *self = SMARTKEY_IBUS_ENGINE(obj);
    SmartKeyIBusRuntime::instance().unregisterEngine(self);
    if (self->cpp != nullptr) {
        g_clear_object(&self->cpp->propList);
        g_clear_object(&self->cpp->toggleProp);
    }
    G_OBJECT_CLASS(smartkey_ibus_engine_parent_class)->dispose(obj);
}

void smartkey_ibus_engine_finalize_impl(GObject *obj) {
    auto *self = SMARTKEY_IBUS_ENGINE(obj);
    if (self->cpp != nullptr) {
        if (self->cpp->session != nullptr) {
            smartkey_session_free_with_engine(
                self->cpp->session, SmartKeyIBusRuntime::instance().engine);
            self->cpp->session = nullptr;
        }
        delete self->cpp;
        self->cpp = nullptr;
    }
    G_OBJECT_CLASS(smartkey_ibus_engine_parent_class)->finalize(obj);
}

} // namespace

static void smartkey_ibus_engine_init(SmartKeyIBusEngine *self) {
    self->cpp = new EngineCppState();
    self->cpp->session = smartkey_session_new();

    IBusText *label = ibus_text_new_from_static_string("SmartKey Autocorrect");
    IBusText *tooltip = ibus_text_new_from_static_string(
        "Enable or pause on-device autocorrect");
    self->cpp->toggleProp = ibus_property_new(
        "SmartKey.Toggle", PROP_TYPE_TOGGLE, label, nullptr, tooltip, TRUE,
        TRUE, PROP_STATE_CHECKED, nullptr);
    g_object_ref_sink(self->cpp->toggleProp);

    self->cpp->propList = ibus_prop_list_new();
    g_object_ref_sink(self->cpp->propList);
    ibus_prop_list_append(self->cpp->propList, self->cpp->toggleProp);

    SmartKeyIBusRuntime::instance().registerEngine(self);
}

static void smartkey_ibus_engine_class_init(SmartKeyIBusEngineClass *klass) {
    GObjectClass *gobjClass = G_OBJECT_CLASS(klass);
    gobjClass->dispose = smartkey_ibus_engine_dispose_impl;
    gobjClass->finalize = smartkey_ibus_engine_finalize_impl;

    IBusEngineClass *engineClass = IBUS_ENGINE_CLASS(klass);
    engineClass->process_key_event = smartkey_ibus_engine_process_key_event;
    engineClass->focus_in = smartkey_ibus_engine_focus_in;
    engineClass->focus_out = smartkey_ibus_engine_focus_out;
    engineClass->focus_in_id = smartkey_ibus_engine_focus_in_id;
    engineClass->focus_out_id = smartkey_ibus_engine_focus_out_id;
    engineClass->reset = smartkey_ibus_engine_reset;
    engineClass->enable = smartkey_ibus_engine_enable;
    engineClass->disable = smartkey_ibus_engine_disable;
    engineClass->set_capabilities = smartkey_ibus_engine_set_capabilities;
    engineClass->set_content_type = smartkey_ibus_engine_set_content_type;
    engineClass->set_surrounding_text =
        smartkey_ibus_engine_set_surrounding_text;
    engineClass->property_activate = smartkey_ibus_engine_property_activate;
}

namespace {

// ---------------------------------------------------------------------------
// D-Bus Reload interface & file monitors
// ---------------------------------------------------------------------------

gboolean onDebouncedDictReload(gpointer userData) {
    auto *rt = static_cast<SmartKeyIBusRuntime *>(userData);
    rt->dictReloadTimerId = 0;
    rt->reloadAll();
    return G_SOURCE_REMOVE;
}

void onDictDirChanged(GFileMonitor *monitor, GFile *file, GFile *otherFile,
                      GFileMonitorEvent eventType, gpointer userData) {
    (void)monitor;
    (void)file;
    (void)otherFile;
    (void)eventType;
    auto *rt = static_cast<SmartKeyIBusRuntime *>(userData);
    if (rt->dictReloadTimerId != 0) {
        g_source_remove(rt->dictReloadTimerId);
    }
    rt->dictReloadTimerId = g_timeout_add(150, onDebouncedDictReload, rt);
}

void onDbusMethodCall(GDBusConnection *connection, const gchar *sender,
                      const gchar *objectPath, const gchar *interfaceName,
                      const gchar *methodName, GVariant *parameters,
                      GDBusMethodInvocation *invocation, gpointer userData) {
    (void)connection;
    (void)sender;
    (void)objectPath;
    (void)interfaceName;
    (void)parameters;
    auto *rt = static_cast<SmartKeyIBusRuntime *>(userData);
    if (g_strcmp0(methodName, "Reload") == 0) {
        rt->reloadAll();
        g_dbus_method_invocation_return_value(invocation,
                                              g_variant_new("(b)", TRUE));
        return;
    }
    g_dbus_method_invocation_return_error(
        invocation, G_DBUS_ERROR, G_DBUS_ERROR_UNKNOWN_METHOD,
        "Unknown method %s", methodName);
}

const GDBusInterfaceVTable kReloadVTable = {
    onDbusMethodCall,
    nullptr,
    nullptr,
    {nullptr, nullptr, nullptr, nullptr, nullptr, nullptr, nullptr, nullptr},
};

void registerReloadObjectOnConn(GDBusConnection *conn,
                                SmartKeyIBusRuntime *rt) {
    if (conn == nullptr || rt == nullptr || rt->dbusRegId != 0 ||
        rt->introspectionData == nullptr) {
        return;
    }
    GError *err = nullptr;
    rt->dbusRegId = g_dbus_connection_register_object(
        conn, "/org/smartkey/IBus1", rt->introspectionData->interfaces[0],
        &kReloadVTable, rt, nullptr, &err);
    if (err != nullptr) {
        g_warning("SmartKey IBus failed to register /org/smartkey/IBus1: %s",
                  err->message);
        g_clear_error(&err);
    }
}

void onBusAcquired(GDBusConnection *conn, const gchar *name, gpointer userData) {
    (void)name;
    auto *rt = static_cast<SmartKeyIBusRuntime *>(userData);
    if (rt != nullptr && conn != nullptr) {
        g_clear_object(&rt->dbusConn);
        rt->dbusConn = G_DBUS_CONNECTION(g_object_ref(conn));
    }
    registerReloadObjectOnConn(conn, rt);
}

#ifndef SMARTKEY_IBUS_NO_MAIN
IBusEngine *onFactoryCreateEngine(IBusFactory *factory,
                                  const gchar *engineName, gpointer userData) {
    (void)factory;
    IBusBus *bus = IBUS_BUS(userData);
    static uint64_t nextEngineId = 1;
    const std::string path =
        "/org/freedesktop/IBus/Engine/" + std::to_string(nextEngineId++);
    GDBusConnection *conn =
        (bus != nullptr) ? ibus_bus_get_connection(bus) : nullptr;
    return IBUS_ENGINE(g_object_new(
        SMARTKEY_TYPE_IBUS_ENGINE, "engine-name",
        (engineName != nullptr) ? engineName : "smartkey:en", "object-path",
        path.c_str(), "connection", conn, "has-focus-id", TRUE, nullptr));
}

void onIBusDisconnected(IBusBus *bus, gpointer userData) {
    (void)bus;
    (void)userData;
    ibus_quit();
}
#endif

} // namespace

SmartKeyIBusRuntime &SmartKeyIBusRuntime::instance() {
    static SmartKeyIBusRuntime rt;
    return rt;
}

bool SmartKeyIBusRuntime::init(bool registerDbusReload,
                               GDBusConnection *existingConn) {
    if (engine != nullptr) {
        return true;
    }
    std::error_code ec;
    const auto cfgDir = resolveConfigDir();
    if (!cfgDir.empty()) {
        std::filesystem::create_directories(cfgDir, ec);
    }
    const auto logDir = resolveStateLogDir();
    if (!logDir.empty()) {
        std::filesystem::create_directories(logDir, ec);
    }

    const auto dictDirList = buildDictSearchDirList();
    const std::string dictDirs = joinPaths(dictDirList);
    const std::string rulesPath =
        cfgDir.empty() ? std::string{} : (cfgDir / "rules.toml").string();
    const std::string statePath =
        cfgDir.empty() ? std::string{}
                       : (cfgDir / "learner_state.json").string();

    engine = smartkey_engine_new_with_dict_dirs(
        dictDirs.c_str(),
        rulesPath.empty() ? nullptr : rulesPath.c_str(),
        statePath.empty() ? nullptr : statePath.c_str(),
        SMARTKEY_PRESET_BALANCED);
    if (engine == nullptr) {
        return false;
    }
    smartkey_engine_set_flush_policy(engine, SMARTKEY_FLUSH_DEFERRED);
    if (!logDir.empty()) {
        smartkey_engine_set_log_dir(engine, logDir.c_str());
    }
    toggleShortcut = loadToggleShortcut();

    for (const auto &dir : dictDirList) {
        GFile *gf = g_file_new_for_path(dir.c_str());
        GFileMonitor *mon =
            g_file_monitor_directory(gf, G_FILE_MONITOR_NONE, nullptr, nullptr);
        g_object_unref(gf);
        if (mon != nullptr) {
            g_signal_connect(mon, "changed", G_CALLBACK(onDictDirChanged),
                             this);
            dictMonitors.push_back(mon);
        }
    }

    if (registerDbusReload) {
        GError *err = nullptr;
        introspectionData =
            g_dbus_node_info_new_for_xml(kReloadIntrospectionXml, &err);
        if (err != nullptr) {
            g_clear_error(&err);
        }
        if (existingConn != nullptr) {
            dbusConn = G_DBUS_CONNECTION(g_object_ref(existingConn));
            registerReloadObjectOnConn(dbusConn, this);
            dbusNameId = g_bus_own_name_on_connection(
                dbusConn, "org.smartkey.IBus1", G_BUS_NAME_OWNER_FLAGS_NONE,
                nullptr, nullptr, nullptr, nullptr);
        } else {
            dbusNameId = g_bus_own_name(
                G_BUS_TYPE_SESSION, "org.smartkey.IBus1",
                G_BUS_NAME_OWNER_FLAGS_NONE, onBusAcquired, nullptr, nullptr,
                this, nullptr);
        }
    }
    return true;
}

void SmartKeyIBusRuntime::shutdown() {
    if (dictReloadTimerId != 0) {
        g_source_remove(dictReloadTimerId);
        dictReloadTimerId = 0;
    }
    for (GFileMonitor *mon : dictMonitors) {
        if (mon != nullptr) {
            g_file_monitor_cancel(mon);
            g_object_unref(mon);
        }
    }
    dictMonitors.clear();

    if (dbusRegId != 0 && dbusConn != nullptr) {
        g_dbus_connection_unregister_object(dbusConn, dbusRegId);
        dbusRegId = 0;
    }
    if (dbusNameId != 0) {
        g_bus_unown_name(dbusNameId);
        dbusNameId = 0;
    }
    g_clear_object(&dbusConn);
    if (introspectionData != nullptr) {
        g_dbus_node_info_unref(introspectionData);
        introspectionData = nullptr;
    }
    if (engine != nullptr) {
        smartkey_engine_flush_now(engine);
        smartkey_engine_free(engine);
        engine = nullptr;
    }
}

void SmartKeyIBusRuntime::registerEngine(SmartKeyIBusEngine *eng) {
    if (eng != nullptr &&
        std::find(activeEngines.begin(), activeEngines.end(), eng) ==
            activeEngines.end()) {
        activeEngines.push_back(eng);
    }
}

void SmartKeyIBusRuntime::unregisterEngine(SmartKeyIBusEngine *eng) {
    activeEngines.erase(
        std::remove(activeEngines.begin(), activeEngines.end(), eng),
        activeEngines.end());
}

void SmartKeyIBusRuntime::reloadAll() {
    if (engine == nullptr) {
        return;
    }
    smartkey_engine_flush_now(engine);
    smartkey_engine_reload_dicts(engine);
    SmartKeySettings dummy{};
    smartkey_engine_get_settings(engine, &dummy);
    toggleShortcut = loadToggleShortcut();
    for (SmartKeyIBusEngine *eng : activeEngines) {
        if (eng != nullptr && eng->cpp != nullptr) {
            if (eng->cpp->session != nullptr) {
                smartkey_session_reset(eng->cpp->session, engine);
            }
            eng->cpp->deleteTracker.resetTrust();
            eng->cpp->hasFreshSurrounding = false;
            recomputeEffectiveProfile(eng);
            syncToggleProperty(eng, false);
        }
    }
}

#ifndef SMARTKEY_IBUS_NO_MAIN

namespace {

int runXmlDiscovery() {
    const std::string dictDirs = joinPaths(buildDictSearchDirList());
    // Pass nullptr for rules/state paths so `--xml` stays strictly read-only.
    SmartKeyEngineHandle *eng = smartkey_engine_new_with_dict_dirs(
        dictDirs.c_str(), nullptr, nullptr, SMARTKEY_PRESET_BALANCED);
    const std::vector<std::string> langs = collectDataLangs(eng);
    if (eng != nullptr) {
        smartkey_engine_free(eng);
    }
    std::cout << ibus::smartkey::formatEnginesXml(langs, SMARTKEY_VERSION);
    return 0;
}

void printUsage() {
    std::cout << "USAGE:\n"
                 "  ibus-engine-smartkey [--ibus | --xml | --version | --help]\n";
}

} // namespace

int main(int argc, char **argv) {
    bool isIBusMode = false;
    bool isXmlMode = false;

    for (int i = 1; i < argc; ++i) {
        const std::string_view arg = argv[i];
        if (arg == "--xml") {
            isXmlMode = true;
        } else if (arg == "--ibus") {
            isIBusMode = true;
        } else if (arg == "--version" || arg == "-v") {
            std::cout << "ibus-engine-smartkey " << SMARTKEY_VERSION << "\n";
            return 0;
        } else if (arg == "--help" || arg == "-h") {
            printUsage();
            return 0;
        }
    }

    if (isXmlMode) {
        return runXmlDiscovery();
    }

    ibus_init();
    if (!SmartKeyIBusRuntime::instance().init(true)) {
        std::cerr << "ibus-engine-smartkey: failed to initialize SmartKey engine\n";
        return 1;
    }

    IBusBus *bus = ibus_bus_new();
    if (bus == nullptr || !ibus_bus_is_connected(bus)) {
        std::cerr << "ibus-engine-smartkey: cannot connect to IBus daemon\n";
        if (bus != nullptr) {
            g_object_unref(bus);
        }
        SmartKeyIBusRuntime::instance().shutdown();
        return 1;
    }
    g_signal_connect(bus, "disconnected", G_CALLBACK(onIBusDisconnected),
                     nullptr);

    GDBusConnection *conn = ibus_bus_get_connection(bus);
    IBusFactory *factory = ibus_factory_new(conn);
    g_signal_connect(factory, "create-engine",
                     G_CALLBACK(onFactoryCreateEngine), bus);

    if (isIBusMode) {
        ibus_bus_request_name(bus, "org.freedesktop.IBus.SmartKey", 0);
    } else {
        SmartKeyEngineHandle *rtEng = SmartKeyIBusRuntime::instance().engine;
        const std::vector<std::string> langs = collectDataLangs(rtEng);
        IBusComponent *comp = ibus_component_new(
            "org.freedesktop.IBus.SmartKey",
            "SmartKey on-device autocorrect engine for IBus", SMARTKEY_VERSION,
            "GPL-3.0-or-later", "segfawlt", "https://github.com/segfawlt/smartkey",
            "", "ibus-smartkey");
        for (const auto &lang : langs) {
            const std::string engName = "smartkey:" + lang;
            const std::string longName =
                ibus::smartkey::displayLanguageName(lang);
            const std::string desc =
                "SmartKey on-device autocorrect (" + lang + ")";
            const std::string sym = ibus::smartkey::toAsciiUpper(lang);
            IBusEngineDesc *descObj = ibus_engine_desc_new(
                engName.c_str(), longName.c_str(), desc.c_str(), lang.c_str(),
                "GPL-3.0-or-later", "segfawlt", "input-keyboard", "default");
            g_object_set(descObj, "symbol", sym.c_str(), "rank", 50, nullptr);
            ibus_component_add_engine(comp, descObj);
        }
        ibus_bus_register_component(bus, comp);
        g_object_unref(comp);
    }

    ibus_main();

    g_object_unref(factory);
    g_object_unref(bus);
    SmartKeyIBusRuntime::instance().shutdown();
    return 0;
}

#endif // SMARTKEY_IBUS_NO_MAIN
