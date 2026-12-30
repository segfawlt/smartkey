/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 *
 * End-to-end smoke & unit verification for `ibus-smartkey`:
 *   1. Engine lang parsing & `--xml` generation (Latin-only, excludes `vi`).
 *   2. GNOME / Wayland client normalization & content-type bypass guards.
 *   3. IBus key decoding & shortcut resets.
 *   4. UTF-8 cursor slicing, mid-word prefix abort, and dropped-delete circuit breaker.
 *   5. Read-only `--xml` subprocess test against `crates/smartkey-core/assets`.
 *   6. Live `SmartKeyIBusEngine` D-Bus test (`has-focus-id`, replace, 1x-BS undo,
 *      missing-capability bypass, `PASSWORD`/`TERMINAL` bypass, `org.smartkey.IBus1.Reload`).
 */

#undef NDEBUG
#include <cassert>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <string>
#include <string_view>
#include <sys/stat.h>
#include <unistd.h>
#include <vector>

#include <gio/gio.h>
#include <ibus.h>

#include "../src/ibus-smartkey.h"
#include "smartkey.h"

struct SmartKeyIBusEngine;

struct SmartKeyIBusRuntime {
    SmartKeyEngineHandle *engine;
    ibus::smartkey::ToggleShortcut toggleShortcut;
    std::vector<GFileMonitor *> dictMonitors;
    guint dictReloadTimerId;
    guint dbusNameId;
    guint dbusRegId;
    GDBusNodeInfo *introspectionData;
    GDBusConnection *dbusConn;
    std::vector<SmartKeyIBusEngine *> activeEngines;

    static SmartKeyIBusRuntime &instance();
    bool init(bool registerDbusReload, GDBusConnection *existingConn = nullptr);
    void shutdown();
    void registerEngine(SmartKeyIBusEngine *eng);
    void unregisterEngine(SmartKeyIBusEngine *eng);
    void reloadAll();
};

GType smartkey_ibus_engine_get_type(void);

namespace {

std::filesystem::path makeTempDir(const char *tag) {
    const auto base = std::filesystem::temp_directory_path();
    std::string tmpl =
        (base / ("smartkey-ibus-smoke-" + std::string(tag) + "-XXXXXX"))
            .string();
    char *made = ::mkdtemp(tmpl.data());
    assert(made != nullptr);
    return std::filesystem::path(made);
}

void pumpMainContext(unsigned iterations = 25, unsigned sleepUs = 2000) {
    GMainContext *ctx = g_main_context_default();
    for (unsigned i = 0; i < iterations; ++i) {
        while (g_main_context_iteration(ctx, FALSE)) {
        }
        ::usleep(sleepUs);
    }
    while (g_main_context_iteration(ctx, FALSE)) {
    }
}

void verifyEngineLangAndXmlFormatting() {
    using namespace ibus::smartkey;

    assert(extractEngineLang("smartkey") == "en");
    assert(extractEngineLang("smartkey:en") == "en");
    assert(extractEngineLang("smartkey:ES") == "es");
    assert(extractEngineLang("smartkey:fr") == "fr");
    assert(extractEngineLang("smartkey:vi").empty());
    assert(extractEngineLang("smartkey:VI").empty());
    assert(extractEngineLang("other:en").empty());
    assert(extractEngineLang("").empty());

    const std::string xml =
        formatEnginesXml({"en", "vi", "es", "en", "fr"}, SMARTKEY_VERSION);
    assert(xml.find("<name>smartkey:en</name>") != std::string::npos);
    assert(xml.find("<name>smartkey:es</name>") != std::string::npos);
    assert(xml.find("<name>smartkey:fr</name>") != std::string::npos);
    assert(xml.find("smartkey:vi") == std::string::npos);
    assert(xml.find("<language>vi</language>") == std::string::npos);
    assert(xml.find("<longname>English (SmartKey)</longname>") !=
           std::string::npos);
    assert(xml.find("<setup>smartkey setup</setup>") != std::string::npos);
    assert(xml.find("<setup>smartkey tui</setup>") == std::string::npos);
    assert(xml.find("<version>" + std::string(SMARTKEY_VERSION) +
                    "</version>") != std::string::npos);

    // ensureUidTempHome: creates 0700 owned dir, rejects symlink and mismatched uid.
    const auto base = makeTempDir("uid-home");
    const uid_t myUid = ::getuid();
    const auto created = ensureUidTempHome(base, myUid);
    assert(!created.empty());
    struct stat st {};
    assert(::lstat(created.c_str(), &st) == 0 && S_ISDIR(st.st_mode) &&
           st.st_uid == myUid && (st.st_mode & 0777) == 0700);
    assert(ensureUidTempHome(base, myUid) == created);

    const auto linkBase = base / "link";
    const auto victim = base / "victim";
    std::filesystem::create_directories(linkBase);
    std::filesystem::create_directories(victim);
    std::filesystem::create_directory_symlink(
        victim, linkBase / ("smartkey-uid-" + std::to_string(myUid)));
    assert(ensureUidTempHome(linkBase, myUid).empty());

    const auto mismatchBase = base / "mismatch";
    std::filesystem::create_directories(
        mismatchBase / ("smartkey-uid-" + std::to_string(myUid + 1)));
    assert(ensureUidTempHome(mismatchBase, myUid + 1).empty());

    std::error_code ec;
    std::filesystem::remove_all(base, ec);
}

void verifyClientNormalizationAndContentTypes() {
    using namespace ibus::smartkey;

    assert(extractClientAppName("").empty());
    assert(extractClientAppName("gnome-shell").empty());
    assert(extractClientAppName("wayland").empty());
    assert(extractClientAppName("gtk4-im").empty());
    assert(extractClientAppName("wayland:gnome-shell").empty());
    assert(extractClientAppName("gtk-im:fake").empty());
    assert(extractClientAppName("gtk4-im:org.gnome.TextEditor") ==
           "org.gnome.TextEditor");
    assert(extractClientAppName("wayland:firefox") == "firefox");

    assert(!isBypassContentType(IBUS_INPUT_PURPOSE_FREE_FORM,
                                IBUS_INPUT_HINT_NONE));
    assert(isBypassContentType(IBUS_INPUT_PURPOSE_PASSWORD,
                               IBUS_INPUT_HINT_NONE));
    assert(isBypassContentType(IBUS_INPUT_PURPOSE_PIN, IBUS_INPUT_HINT_NONE));
    assert(isBypassContentType(IBUS_INPUT_PURPOSE_URL, IBUS_INPUT_HINT_NONE));
    assert(isBypassContentType(IBUS_INPUT_PURPOSE_EMAIL, IBUS_INPUT_HINT_NONE));
    assert(
        isBypassContentType(IBUS_INPUT_PURPOSE_NUMBER, IBUS_INPUT_HINT_NONE));
    assert(
        isBypassContentType(IBUS_INPUT_PURPOSE_DIGITS, IBUS_INPUT_HINT_NONE));
    assert(isBypassContentType(IBUS_INPUT_PURPOSE_PHONE, IBUS_INPUT_HINT_NONE));
    assert(isBypassContentType(IBUS_INPUT_PURPOSE_TERMINAL,
                               IBUS_INPUT_HINT_NONE));
    assert(isBypassContentType(IBUS_INPUT_PURPOSE_FREE_FORM,
                               IBUS_INPUT_HINT_NO_SPELLCHECK));
    assert(isBypassContentType(IBUS_INPUT_PURPOSE_FREE_FORM,
                               IBUS_INPUT_HINT_PRIVATE));
}

void verifyKeyDecoding() {
    using namespace ibus::smartkey;

    bool isReset = false;
    uint8_t kind = 0;
    uint32_t cp = 0;

    assert(!decodeIBusKeyEvent(IBUS_KEY_a, IBUS_RELEASE_MASK, isReset, kind, cp));
    assert(!decodeIBusKeyEvent(IBUS_KEY_Shift_L, 0, isReset, kind, cp));

    assert(decodeIBusKeyEvent(IBUS_KEY_a, 0, isReset, kind, cp));
    assert(!isReset && kind == kKeyChar && cp == 'a');

    assert(decodeIBusKeyEvent(IBUS_KEY_ntilde, 0, isReset, kind, cp));
    assert(!isReset && kind == kKeyChar && cp == 0x00F1);

    assert(decodeIBusKeyEvent(IBUS_KEY_BackSpace, IBUS_CONTROL_MASK, isReset,
                              kind, cp));
    assert(!isReset && kind == kKeyCtrlBackSpace);

    assert(decodeIBusKeyEvent(IBUS_KEY_c, IBUS_CONTROL_MASK, isReset, kind, cp));
    assert(isReset);

    assert(decodeIBusKeyEvent(IBUS_KEY_Left, 0, isReset, kind, cp));
    assert(!isReset && kind == kKeyNavOrClick);

    const auto sc = ToggleShortcut::parse("Control+Alt+s");
    assert(sc.enabled);
    assert(sc.matches(IBUS_KEY_s, IBUS_CONTROL_MASK | IBUS_MOD1_MASK));
    assert(!sc.matches(IBUS_KEY_s, IBUS_CONTROL_MASK));

    // Non-ASCII UCS-4 keyvals (`đ` U+0111 / `Đ` U+0110, `€` U+20AC) must use
    // Unicode case folding (`g_unichar_tolower`) without UB.
    const uint32_t kvLowerDStroke = ibus_unicode_to_keyval(0x0111); // `đ`
    const uint32_t kvUpperDStroke = ibus_unicode_to_keyval(0x0110); // `Đ`
    const uint32_t kvEuro = ibus_unicode_to_keyval(0x20AC);         // `€`
    assert(kvLowerDStroke != 0 && kvUpperDStroke != 0 && kvEuro != 0);

    const ToggleShortcut scLowerDStroke{true, kvLowerDStroke,
                                        IBUS_CONTROL_MASK};
    assert(scLowerDStroke.matches(kvLowerDStroke, IBUS_CONTROL_MASK));
    assert(scLowerDStroke.matches(kvUpperDStroke, IBUS_CONTROL_MASK));
    assert(scLowerDStroke.matches(0x01000110, IBUS_CONTROL_MASK));
    assert(!scLowerDStroke.matches(IBUS_KEY_d, IBUS_CONTROL_MASK));
    assert(!scLowerDStroke.matches(kvEuro, IBUS_CONTROL_MASK));

    const ToggleShortcut scUpperDStroke{true, kvUpperDStroke,
                                        IBUS_CONTROL_MASK};
    assert(scUpperDStroke.matches(kvLowerDStroke, IBUS_CONTROL_MASK));
    assert(scUpperDStroke.matches(kvUpperDStroke, IBUS_CONTROL_MASK));

    const ToggleShortcut scEuro{true, kvEuro, IBUS_CONTROL_MASK};
    assert(scEuro.matches(kvEuro, IBUS_CONTROL_MASK));
    assert(scEuro.matches(0x010020AC, IBUS_CONTROL_MASK));
    assert(!scEuro.matches(kvLowerDStroke, IBUS_CONTROL_MASK));
    assert(!scEuro.matches(IBUS_KEY_e, IBUS_CONTROL_MASK));

    const ToggleShortcut scFn{true, IBUS_KEY_F1, IBUS_CONTROL_MASK};
    assert(scFn.matches(IBUS_KEY_F1, IBUS_CONTROL_MASK));
    assert(!scFn.matches(IBUS_KEY_F2, IBUS_CONTROL_MASK));
}

void verifyUtf8AndDroppedDeleteGuards() {
    using namespace ibus::smartkey;

    assert(hasPrecedingWordChar("abcteh", 6, 3));
    assert(!hasPrecedingWordChar("abc teh", 7, 3));
    assert(hasPrecedingWordChar("caféteh", 7, 3));
    assert(!hasPrecedingWordChar("café teh", 8, 3));

    SurroundingDeleteTracker tracker;
    assert(tracker.canIssueDelete());

    // Simulate dropped delete: `teh` -> `dontdon't ` style check (`teh` + `the `).
    tracker.recordPendingDelete("teh", 3, 3, "the ", true);
    const auto vDropped = tracker.onSurroundingUpdate("tehthe ", 7, 7);
    assert(vDropped == DeleteCheckVerdict::DroppedDeletion);
    assert(tracker.isUntrusted());
    assert(!tracker.canIssueDelete());

    // `reset()` preserves trust latch; `resetTrust()` clears it.
    tracker.reset();
    assert(tracker.isUntrusted());
    tracker.resetTrust();
    assert(!tracker.isUntrusted());
    assert(tracker.canIssueDelete());

    // 3 consecutive unanswered deletes also latch untrusted.
    tracker.recordPendingDelete("a teh", 5, 3, "the ", true);
    tracker.recordPendingDelete("a teh", 5, 3, "the ", true);
    tracker.recordPendingDelete("a teh", 5, 3, "the ", true);
    tracker.recordPendingDelete("a teh", 5, 3, "the ", true);
    assert(tracker.isUntrusted());

    // Pre-delete echo and intermediate 2-step deletedCursor yield StalePreCommit;
    // periodic prefix replace yields Confirmed; unrelated jump yields Stale.
    tracker.resetTrust();
    tracker.recordPendingDelete("dont", 4, 4, "don't ", true);
    assert(tracker.onSurroundingUpdate("dont", 4, 4) ==
           DeleteCheckVerdict::StalePreCommit);
    assert(tracker.onSurroundingUpdate("", 0, 0) ==
           DeleteCheckVerdict::StalePreCommit);

    tracker.recordPendingDelete("dontdontdontdontdontdont", 24, 4, "don't ", true);
    assert(tracker.onSurroundingUpdate("dontdontdontdontdontdon't ", 26, 26) ==
           DeleteCheckVerdict::Confirmed);
    assert(!tracker.isUntrusted());

    tracker.recordPendingDelete("teh", 3, 3, "the ", true);
    assert(tracker.onSurroundingUpdate("somewhere else", 14, 14) ==
           DeleteCheckVerdict::Stale);

    // Partial 1-of-3 dropped deletion (`"te"` left before `"the "`).
    tracker.resetTrust();
    tracker.recordPendingDelete("teh", 3, 3, "the ", true);
    assert(tracker.onSurroundingUpdate("tethe ", 6, 6) ==
           DeleteCheckVerdict::DroppedDeletion);
    assert(tracker.isUntrusted());

    // Partial intermediate pre-commit (`"te"` at cursor 2) yields StalePreCommit.
    tracker.resetTrust();
    tracker.recordPendingDelete("teh", 3, 3, "the ", true);
    assert(tracker.onSurroundingUpdate("te", 2, 2) ==
           DeleteCheckVerdict::StalePreCommit);
    assert(!tracker.isUntrusted());
}

void verifyXmlSubprocessReadOnly(const std::string &engineBin,
                                 const std::string &assetsDir) {
    const auto tmpCfg = makeTempDir("xml-cfg");
    const auto tmpDicts = makeTempDir("xml-dicts");
    std::filesystem::copy_file(assetsDir + "/en_lexicon.skdict",
                               tmpDicts / "en.skdict");
    std::filesystem::copy_file(assetsDir + "/vi_lexicon.skdict",
                               tmpDicts / "vi.skdict");

    gchar **envp = g_get_environ();
    envp = g_environ_setenv(envp, "SMARTKEY_DICT_DIR", tmpDicts.c_str(), TRUE);
    envp = g_environ_setenv(envp, "XDG_CONFIG_HOME", tmpCfg.c_str(), TRUE);

    const gchar *argv[] = {engineBin.c_str(), "--xml", nullptr};
    gchar *stdoutStr = nullptr;
    gchar *stderrStr = nullptr;
    gint exitStatus = 0;
    GError *err = nullptr;
    const gboolean spawned = g_spawn_sync(
        nullptr, const_cast<gchar **>(argv), envp, G_SPAWN_DEFAULT, nullptr,
        nullptr, &stdoutStr, &stderrStr, &exitStatus, &err);
    g_strfreev(envp);
    assert(spawned);
    assert(err == nullptr);
    assert(g_spawn_check_wait_status(exitStatus, &err));
    assert(err == nullptr);

    const std::string out = stdoutStr != nullptr ? stdoutStr : "";
    g_free(stdoutStr);
    g_free(stderrStr);

    assert(out.find("<name>smartkey:en</name>") != std::string::npos);
    assert(out.find("smartkey:vi") == std::string::npos);
    assert(out.find("<setup>smartkey setup</setup>") != std::string::npos);
    assert(out.find("<setup>smartkey tui</setup>") == std::string::npos);
    assert(!std::filesystem::exists(tmpCfg / "smartkey" / "rules.toml"));

    // Parse full component wrapper with libibus XML parser.
    const auto compXmlPath = tmpCfg / "component.xml";
    {
        std::ofstream f(compXmlPath);
        f << "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n"
          << "<component>\n"
          << "<name>org.freedesktop.IBus.SmartKey</name>\n"
          << "<description>SmartKey</description>\n"
          << "<exec>" << engineBin << " --ibus</exec>\n"
          << "<version>" << SMARTKEY_VERSION << "</version>\n"
          << out
          << "</component>\n";
    }
    IBusComponent *comp = ibus_component_new_from_file(compXmlPath.c_str());
    assert(comp != nullptr);
    const char *compVersion = ibus_component_get_version(comp);
    assert(compVersion != nullptr &&
           std::string_view(compVersion) == SMARTKEY_VERSION);
    GList *engines = ibus_component_get_engines(comp);
    assert(engines != nullptr);
    bool foundEn = false;
    bool foundVi = false;
    for (GList *it = engines; it != nullptr; it = it->next) {
        IBusEngineDesc *desc = IBUS_ENGINE_DESC(it->data);
        const char *name = ibus_engine_desc_get_name(desc);
        if (name != nullptr && std::string_view(name) == "smartkey:en") {
            foundEn = true;
            const char *setupCmd = ibus_engine_desc_get_setup(desc);
            assert(setupCmd != nullptr &&
                   std::string_view(setupCmd) == "smartkey setup");
        }
        if (name != nullptr && std::string_view(name) == "smartkey:vi") {
            foundVi = true;
        }
    }
    assert(foundEn);
    assert(!foundVi);
    g_object_unref(comp);

    std::error_code ec;
    std::filesystem::remove_all(tmpCfg, ec);
    std::filesystem::remove_all(tmpDicts, ec);
}

struct CapturedSignal {
    std::string kind;
    int32_t offset = 0;
    uint32_t nchars = 0;
    std::string text;
};

struct SignalLog {
    std::vector<CapturedSignal> events;
};

void onEngineDbusSignal(GDBusConnection *connection, const gchar *senderName,
                        const gchar *objectPath, const gchar *interfaceName,
                        const gchar *signalName, GVariant *parameters,
                        gpointer userData) {
    (void)connection;
    (void)senderName;
    (void)objectPath;
    (void)interfaceName;
    auto *log = static_cast<SignalLog *>(userData);
    if (g_strcmp0(signalName, "DeleteSurroundingText") == 0) {
        gint32 offset = 0;
        guint32 nchars = 0;
        g_variant_get(parameters, "(iu)", &offset, &nchars);
        log->events.push_back({"DeleteSurroundingText", offset, nchars, ""});
    } else if (g_strcmp0(signalName, "CommitText") == 0) {
        GVariant *textVar = nullptr;
        g_variant_get(parameters, "(v)", &textVar);
        IBusSerializable *ser = ibus_serializable_deserialize(textVar);
        g_variant_unref(textVar);
        std::string txt;
        if (ser != nullptr && IBUS_IS_TEXT(ser)) {
            const gchar *s = ibus_text_get_text(IBUS_TEXT(ser));
            if (s != nullptr) {
                txt = s;
            }
        }
        if (ser != nullptr) {
            g_object_unref(ser);
        }
        log->events.push_back({"CommitText", 0, 0, txt});
    }
}

void typeWord(IBusEngine *eng, IBusEngineClass *klass, const char *s) {
    for (const unsigned char *p = reinterpret_cast<const unsigned char *>(s);
         *p != '\0'; ++p) {
        const guint kv = ibus_unicode_to_keyval(static_cast<gunichar>(*p));
        klass->process_key_event(eng, kv, 0, 0);
    }
}

void verifyEndToEndDbusTypingUndoAndBypass(const std::string &assetsDir) {
    const auto tmpRoot = makeTempDir("dbus-e2e");
    const auto cfgDir = tmpRoot / "cfg";
    const auto dataDir = tmpRoot / "data";
    const auto stateDir = tmpRoot / "state";
    const auto dictDir = tmpRoot / "dicts";
    std::filesystem::create_directories(cfgDir);
    std::filesystem::create_directories(dataDir);
    std::filesystem::create_directories(stateDir);
    std::filesystem::create_directories(dictDir);
    std::filesystem::copy_file(assetsDir + "/en_lexicon.skdict",
                               dictDir / "en.skdict");

    g_setenv("XDG_CONFIG_HOME", cfgDir.c_str(), TRUE);
    g_setenv("XDG_DATA_HOME", dataDir.c_str(), TRUE);
    g_setenv("XDG_STATE_HOME", stateDir.c_str(), TRUE);
    g_setenv("SMARTKEY_DICT_DIR", dictDir.c_str(), TRUE);

    ibus_init();

    GError *err = nullptr;
    GDBusConnection *conn =
        g_bus_get_sync(G_BUS_TYPE_SESSION, nullptr, &err);
    assert(conn != nullptr && err == nullptr);

    assert(SmartKeyIBusRuntime::instance().init(true, conn));
    pumpMainContext(15, 2000);

    const char *objPath = "/org/freedesktop/IBus/Engine/Smoke1";
    SignalLog log{};
    const guint subId = g_dbus_connection_signal_subscribe(
        conn, nullptr, "org.freedesktop.IBus.Engine", nullptr, objPath, nullptr,
        G_DBUS_SIGNAL_FLAGS_NONE, onEngineDbusSignal, &log, nullptr);
    assert(subId != 0);
    g_dbus_connection_flush_sync(conn, nullptr, &err);
    assert(err == nullptr);

    IBusEngine *eng = IBUS_ENGINE(g_object_new(
        smartkey_ibus_engine_get_type(), "engine-name", "smartkey:en",
        "object-path", objPath, "connection", conn, "has-focus-id", TRUE,
        nullptr));
    assert(eng != nullptr);

    gboolean hasFocusId = FALSE;
    g_object_get(eng, "has-focus-id", &hasFocusId, nullptr);
    assert(hasFocusId == TRUE);

    IBusEngineClass *klass = IBUS_ENGINE_GET_CLASS(eng);
    klass->enable(eng);
    klass->focus_in_id(eng, "/org/freedesktop/IBus/InputContext_1",
                       "gtk4-im:org.gnome.TextEditor");
    klass->set_capabilities(eng, IBUS_CAP_SURROUNDING_TEXT);

    // Case A: normal prose autocorrect + 1-BackSpace undo.
    log.events.clear();
    typeWord(eng, klass, "teh ");
    pumpMainContext();
    assert(log.events.size() == 2);
    assert(log.events[0].kind == "DeleteSurroundingText");
    assert(log.events[0].offset == -3 && log.events[0].nchars == 3);
    assert(log.events[1].kind == "CommitText");
    assert(log.events[1].text == "the ");

    // Feed updated surrounding text as the client would, then verify Stepwise 2-step BackSpace undo.
    IBusText *afterFix = ibus_text_new_from_static_string("the ");
    g_object_ref_sink(afterFix);
    klass->set_surrounding_text(eng, afterFix, 4, 4);
    g_object_unref(afterFix);

    // 1st BackSpace pops trailing boundary `' '` via PassThrough.
    log.events.clear();
    const gboolean bs1 =
        klass->process_key_event(eng, IBUS_KEY_BackSpace, 0, 0);
    assert(bs1 == FALSE);
    pumpMainContext();
    assert(log.events.empty());

    IBusText *afterSpaceDel = ibus_text_new_from_static_string("the");
    g_object_ref_sink(afterSpaceDel);
    klass->set_surrounding_text(eng, afterSpaceDel, 3, 3);
    g_object_unref(afterSpaceDel);

    // 2nd BackSpace reverts `"the"` -> `"teh"`.
    log.events.clear();
    const gboolean bs2 =
        klass->process_key_event(eng, IBUS_KEY_BackSpace, 0, 0);
    assert(bs2 == TRUE);
    pumpMainContext();
    assert(log.events.size() == 2);
    assert(log.events[0].kind == "DeleteSurroundingText");
    assert(log.events[0].offset == -3 && log.events[0].nchars == 3);
    assert(log.events[1].kind == "CommitText");
    assert(log.events[1].text == "teh");

    // Case B: missing IBUS_CAP_SURROUNDING_TEXT (e.g. GPU terminal) -> pass-through.
    klass->focus_out_id(eng, "/org/freedesktop/IBus/InputContext_1");
    klass->focus_in_id(eng, "/org/freedesktop/IBus/InputContext_2", "gnome-shell");
    klass->set_capabilities(eng, 0);
    log.events.clear();
    typeWord(eng, klass, "teh ");
    pumpMainContext();
    assert(log.events.empty());

    // Case C: IBUS_INPUT_PURPOSE_PASSWORD and TERMINAL -> pass-through even with surrounding cap.
    klass->set_capabilities(eng, IBUS_CAP_SURROUNDING_TEXT);
    klass->set_content_type(eng, IBUS_INPUT_PURPOSE_PASSWORD,
                            IBUS_INPUT_HINT_NONE);
    log.events.clear();
    typeWord(eng, klass, "teh ");
    pumpMainContext();
    assert(log.events.empty());

    klass->set_content_type(eng, IBUS_INPUT_PURPOSE_TERMINAL,
                            IBUS_INPUT_HINT_NONE);
    log.events.clear();
    typeWord(eng, klass, "teh ");
    pumpMainContext();
    assert(log.events.empty());

    klass->set_content_type(eng, IBUS_INPUT_PURPOSE_FREE_FORM,
                            IBUS_INPUT_HINT_PRIVATE);
    log.events.clear();
    typeWord(eng, klass, "teh ");
    pumpMainContext();
    assert(log.events.empty());

    // Restore free-form prose and confirm autocorrect works before Reload test.
    klass->set_content_type(eng, IBUS_INPUT_PURPOSE_FREE_FORM,
                            IBUS_INPUT_HINT_NONE);
    klass->focus_out_id(eng, "/org/freedesktop/IBus/InputContext_2");
    klass->focus_in_id(eng, "/org/freedesktop/IBus/InputContext_3",
                       "gtk4-im:org.gnome.TextEditor");
    klass->set_capabilities(eng, IBUS_CAP_SURROUNDING_TEXT);

    // Case D: Disable via rules.toml and invoke org.smartkey.IBus1.Reload over D-Bus.
    {
        const auto rulesPath = cfgDir / "smartkey" / "rules.toml";
        std::ifstream in(rulesPath);
        std::string content((std::istreambuf_iterator<char>(in)),
                            std::istreambuf_iterator<char>());
        const auto pos = content.find("enabled = true");
        assert(pos != std::string::npos);
        content.replace(pos, std::strlen("enabled = true"), "enabled = false");
        std::ofstream out(rulesPath, std::ios::trunc);
        out << content;
    }

    struct ReloadAsyncState {
        bool done = false;
        bool ok = false;
    } reloadState{};

    g_dbus_connection_call(
        conn, "org.smartkey.IBus1", "/org/smartkey/IBus1",
        "org.smartkey.IBus1", "Reload", nullptr, G_VARIANT_TYPE("(b)"),
        G_DBUS_CALL_FLAGS_NONE, 2000, nullptr,
        [](GObject *source, GAsyncResult *res, gpointer ud) {
            auto *st = static_cast<ReloadAsyncState *>(ud);
            GError *callErr = nullptr;
            GVariant *ret = g_dbus_connection_call_finish(
                G_DBUS_CONNECTION(source), res, &callErr);
            if (ret != nullptr) {
                gboolean val = FALSE;
                g_variant_get(ret, "(b)", &val);
                st->ok = (val == TRUE);
                g_variant_unref(ret);
            }
            if (callErr != nullptr) {
                g_clear_error(&callErr);
            }
            st->done = true;
        },
        &reloadState);

    for (int i = 0; i < 100 && !reloadState.done; ++i) {
        pumpMainContext(5, 2000);
    }
    assert(reloadState.done);
    assert(reloadState.ok);

    log.events.clear();
    typeWord(eng, klass, "teh ");
    pumpMainContext();
    assert(log.events.empty());

    klass->disable(eng);
    g_object_unref(eng);
    g_dbus_connection_signal_unsubscribe(conn, subId);
    SmartKeyIBusRuntime::instance().shutdown();
    g_object_unref(conn);

    std::error_code ec;
    std::filesystem::remove_all(tmpRoot, ec);
}

void verifyProductionDbusLifecycle(const std::string &assetsDir) {
    const auto tmpRoot = makeTempDir("dbus-prod-lifecycle");
    const auto cfgDir = tmpRoot / "cfg";
    const auto dataDir = tmpRoot / "data";
    const auto stateDir = tmpRoot / "state";
    const auto dictDir = tmpRoot / "dicts";
    std::filesystem::create_directories(cfgDir);
    std::filesystem::create_directories(dataDir);
    std::filesystem::create_directories(stateDir);
    std::filesystem::create_directories(dictDir);
    std::filesystem::copy_file(assetsDir + "/en_lexicon.skdict",
                               dictDir / "en.skdict");

    g_setenv("XDG_CONFIG_HOME", cfgDir.c_str(), TRUE);
    g_setenv("XDG_DATA_HOME", dataDir.c_str(), TRUE);
    g_setenv("XDG_STATE_HOME", stateDir.c_str(), TRUE);
    g_setenv("SMARTKEY_DICT_DIR", dictDir.c_str(), TRUE);

    ibus_init();

    auto &rt = SmartKeyIBusRuntime::instance();
    assert(rt.init(true));

    for (int i = 0; i < 100 && (rt.dbusConn == nullptr || rt.dbusRegId == 0);
         ++i) {
        pumpMainContext(5, 2000);
    }
    assert(rt.dbusConn != nullptr);
    assert(rt.dbusRegId != 0);
    assert(rt.introspectionData != nullptr);

    GError *err = nullptr;
    GDBusConnection *conn =
        g_bus_get_sync(G_BUS_TYPE_SESSION, nullptr, &err);
    assert(conn != nullptr && err == nullptr);
    const gchar *uniqueName = g_dbus_connection_get_unique_name(conn);
    assert(uniqueName != nullptr);

    struct CallState {
        bool done = false;
        bool ok = false;
        bool failed = false;
    };

    CallState reloadState{};
    g_dbus_connection_call(
        conn, "org.smartkey.IBus1", "/org/smartkey/IBus1",
        "org.smartkey.IBus1", "Reload", nullptr, G_VARIANT_TYPE("(b)"),
        G_DBUS_CALL_FLAGS_NONE, 2000, nullptr,
        [](GObject *source, GAsyncResult *res, gpointer ud) {
            auto *st = static_cast<CallState *>(ud);
            GError *callErr = nullptr;
            GVariant *ret = g_dbus_connection_call_finish(
                G_DBUS_CONNECTION(source), res, &callErr);
            if (ret != nullptr) {
                gboolean val = FALSE;
                g_variant_get(ret, "(b)", &val);
                st->ok = (val == TRUE);
                g_variant_unref(ret);
            } else {
                st->failed = true;
            }
            if (callErr != nullptr) {
                g_clear_error(&callErr);
            }
            st->done = true;
        },
        &reloadState);

    for (int i = 0; i < 100 && !reloadState.done; ++i) {
        pumpMainContext(5, 2000);
    }
    assert(reloadState.done && reloadState.ok && !reloadState.failed);

    rt.shutdown();
    assert(rt.dbusConn == nullptr);
    assert(rt.dbusRegId == 0);
    assert(rt.dbusNameId == 0);
    assert(rt.introspectionData == nullptr);
    assert(rt.engine == nullptr);
    pumpMainContext(15, 2000);

    // Calling `/org/smartkey/IBus1` on our own connection must now fail because
    // `shutdown()` unregistered the object before freeing `introspectionData`.
    CallState postShutdownState{};
    g_dbus_connection_call(
        conn, uniqueName, "/org/smartkey/IBus1", "org.smartkey.IBus1",
        "Reload", nullptr, G_VARIANT_TYPE("(b)"), G_DBUS_CALL_FLAGS_NONE, 2000,
        nullptr,
        [](GObject *source, GAsyncResult *res, gpointer ud) {
            auto *st = static_cast<CallState *>(ud);
            GError *callErr = nullptr;
            GVariant *ret = g_dbus_connection_call_finish(
                G_DBUS_CONNECTION(source), res, &callErr);
            if (ret != nullptr) {
                st->ok = true;
                g_variant_unref(ret);
            } else {
                st->failed = true;
            }
            if (callErr != nullptr) {
                g_clear_error(&callErr);
            }
            st->done = true;
        },
        &postShutdownState);

    for (int i = 0; i < 100 && !postShutdownState.done; ++i) {
        pumpMainContext(5, 2000);
    }
    assert(postShutdownState.done && !postShutdownState.ok &&
           postShutdownState.failed);

    g_object_unref(conn);

    std::error_code ec;
    std::filesystem::remove_all(tmpRoot, ec);
}

} // namespace

int main(int argc, char **argv) {
    assert(argc >= 3);
    const std::string engineBin = argv[1];
    const std::string assetsDir = argv[2];

    verifyEngineLangAndXmlFormatting();
    verifyClientNormalizationAndContentTypes();
    verifyKeyDecoding();
    verifyUtf8AndDroppedDeleteGuards();
    verifyXmlSubprocessReadOnly(engineBin, assetsDir);
    verifyEndToEndDbusTypingUndoAndBypass(assetsDir);
    verifyProductionDbusLifecycle(assetsDir);

    std::cout << "engine_smoke: all checks passed\n";
    return 0;
}
