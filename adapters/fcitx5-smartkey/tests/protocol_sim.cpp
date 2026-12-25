/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 *
 * Deterministic virtual-clock protocol simulator for SmartKeyAddon.
 * Links smartkey-addon.cpp + libsmartkey_ffi.a with zero sleep() calls.
 */

#undef NDEBUG
#include <cassert>
#include <chrono>
#include <cstdint>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <functional>
#include <iostream>
#include <memory>
#include <queue>
#include <random>
#include <string>
#include <string_view>
#include <sys/stat.h>
#include <unistd.h>
#include <utility>
#include <vector>

#include <fcitx-utils/capabilityflags.h>
#include <fcitx-utils/event.h>
#include <fcitx-utils/key.h>
#include <fcitx-utils/keysym.h>
#include <fcitx/event.h>
#include <fcitx/focusgroup.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputcontextmanager.h>
#include <fcitx/surroundingtext.h>

#include "../src/smartkey-addon.h"

namespace fcitx::smartkey {

struct SmartKeyProtocolSimPeer {
    static void keyEvent(SmartKeyAddon &a, KeyEvent &ev) { a.onKeyEvent(ev); }
    static void postKeyEvent(SmartKeyAddon &a, KeyEvent &ev) { a.onPostKeyEvent(ev); }
    static void commitString(SmartKeyAddon &a, CommitStringEvent &ev) { a.onCommitString(ev); }
    static void updatePreedit(SmartKeyAddon &a, InputContext *ic) {
        InputContextEvent ev(ic, EventType::InputContextUpdatePreedit);
        a.onUpdatePreedit(ev);
    }
    static void surroundingUpdated(SmartKeyAddon &a, InputContext *ic) {
        InputContextEvent ev(ic, EventType::InputContextSurroundingTextUpdated);
        a.onSurroundingTextUpdated(ev);
    }
    static void focusOut(SmartKeyAddon &a, InputContext *ic) { a.focusOutContext(ic); }
    static void icReset(SmartKeyAddon &a, InputContext *ic) { a.onInputContextReset(ic); }
    static void switchIm(SmartKeyAddon &a, InputContext *ic) { a.onSwitchInputMethod(ic); }
    static void destroyContext(SmartKeyAddon &a, InputContext *ic) {
        a.onInputContextDestroyed(ic);
    }
    static SmartKeyState *state(SmartKeyAddon &a, InputContext *ic) {
        return (ic != nullptr && a.factory_.registered()) ? ic->propertyFor(&a.factory_)
                                                          : nullptr;
    }
    static SmartKeyEngineHandle *engine(SmartKeyAddon &a) { return a.engine_; }
    static uint8_t classify(SmartKeyAddon &a, InputContext *ic, const char **reason = nullptr) {
        return a.classifyProfile(ic, normalizeProgramId(ic->program()), reason);
    }
    static void applyDeleteAndCommit(SmartKeyAddon &a, InputContext *ic, SmartKeyState *st,
                                     const SmartKeyAction &act) {
        a.applyDeleteAndCommit(ic, st, act);
    }
    static void scheduleNextPacedKey(SmartKeyAddon &a, InputContext *ic, SmartKeyState *st) {
        a.scheduleNextPacedKey(ic, st);
    }
};

} // namespace fcitx::smartkey

namespace {

using namespace fcitx;
using namespace fcitx::smartkey;

struct ScopedTempEnv {
    std::filesystem::path root;
    std::filesystem::path cfg;
    std::filesystem::path state;
    ScopedTempEnv() {
        auto tmpl = (std::filesystem::temp_directory_path() / "smartkey_psim_XXXXXX").string();
        char *created = ::mkdtemp(tmpl.data());
        assert(created != nullptr);
        root = created;
        assert(::chmod(root.c_str(), 0700) == 0);
        const auto home = root / "home";
        cfg = root / "config";
        const auto data = root / "data";
        state = root / "state";
        const auto dicts = root / "dicts";
        assert(ensureOwnerDir0700(home));
        assert(ensureOwnerDir0700(cfg));
        assert(ensureOwnerDir0700(cfg / "smartkey"));
        assert(ensureOwnerDir0700(data));
        assert(ensureOwnerDir0700(state));
        assert(ensureOwnerDir0700(dicts));
#ifdef SMARTKEY_TEST_ASSETS_DIR
        const std::filesystem::path assets(SMARTKEY_TEST_ASSETS_DIR);
        if (std::filesystem::exists(assets / "en_lexicon.skdict")) {
            std::filesystem::copy_file(assets / "en_lexicon.skdict", dicts / "en.skdict",
                                       std::filesystem::copy_options::overwrite_existing);
        }
        if (std::filesystem::exists(assets / "vi_lexicon.skdict")) {
            std::filesystem::copy_file(assets / "vi_lexicon.skdict", dicts / "vi.skdict",
                                       std::filesystem::copy_options::overwrite_existing);
        }
#endif
        ::setenv("HOME", home.c_str(), 1);
        ::setenv("XDG_CONFIG_HOME", cfg.c_str(), 1);
        ::setenv("XDG_DATA_HOME", data.c_str(), 1);
        ::setenv("XDG_STATE_HOME", state.c_str(), 1);
        ::setenv("SMARTKEY_DICT_DIR", dicts.c_str(), 1);
    }
    void writeRulesToml(std::string_view content) const {
        std::ofstream out(cfg / "smartkey" / "rules.toml", std::ios::trunc);
        assert(out.good());
        out << content;
    }
    std::string readTraceLogs() const {
        const auto logDir = state / "smartkey" / "logs";
        if (!std::filesystem::exists(logDir)) {
            return {};
        }
        std::string all;
        for (const auto &entry : std::filesystem::directory_iterator(logDir)) {
            if (!entry.is_regular_file()) {
                continue;
            }
            const auto name = entry.path().filename().string();
            if (name.starts_with("trace-") && name.ends_with(".jsonl")) {
                std::ifstream in(entry.path());
                all.append((std::istreambuf_iterator<char>(in)),
                           std::istreambuf_iterator<char>());
            }
        }
        return all;
    }
    ~ScopedTempEnv() {
        std::error_code ec;
        std::filesystem::remove_all(root, ec);
    }
    ScopedTempEnv(const ScopedTempEnv &) = delete;
    ScopedTempEnv &operator=(const ScopedTempEnv &) = delete;
};

struct VirtualClock {
    struct Entry {
        uint64_t fireUsec = 0;
        uint64_t seq = 0;
        std::shared_ptr<bool> cancelled;
        std::function<void()> cb;
        bool operator>(const Entry &o) const {
            return fireUsec != o.fireUsec ? fireUsec > o.fireUsec : seq > o.seq;
        }
    };

    struct Handle final : EventSourceTime {
        uint64_t fireUsec = 0;
        uint64_t accUsec = 0;
        std::shared_ptr<bool> cancelled;
        Handle(uint64_t t, std::shared_ptr<bool> c) : fireUsec(t), cancelled(std::move(c)) {}
        ~Handle() override { *cancelled = true; }
        bool isEnabled() const override { return !*cancelled; }
        void setEnabled(bool en) override {
            if (!en) {
                *cancelled = true;
            }
        }
        bool isOneShot() const override { return true; }
        void setOneShot() override {}
        uint64_t time() const override { return fireUsec; }
        void setTime(uint64_t t) override { fireUsec = t; }
        uint64_t accuracy() const override { return accUsec; }
        void setAccuracy(uint64_t a) override { accUsec = a; }
        clockid_t clock() const override { return CLOCK_MONOTONIC; }
    };

    uint64_t nowUsec = 1'000'000;
    uint64_t nextSeq = 1;
    std::priority_queue<Entry, std::vector<Entry>, std::greater<Entry>> pq;

    uint64_t nowMs() const { return nowUsec / 1000; }

    std::unique_ptr<EventSourceTime> schedule(uint64_t delayUsec, std::function<void()> cb) {
        auto flag = std::make_shared<bool>(false);
        const uint64_t fire = nowUsec + delayUsec;
        pq.push(Entry{fire, nextSeq++, flag, std::move(cb)});
        return std::make_unique<Handle>(fire, std::move(flag));
    }

    void advanceTo(uint64_t targetUsec) {
        assert(targetUsec >= nowUsec);
        while (!pq.empty() && pq.top().fireUsec <= targetUsec) {
            Entry e = std::move(const_cast<Entry &>(pq.top()));
            pq.pop();
            if (*e.cancelled) {
                continue;
            }
            nowUsec = e.fireUsec;
            *e.cancelled = true;
            if (e.cb) {
                e.cb();
            }
        }
        nowUsec = targetUsec;
    }

    void advanceByUsec(uint64_t deltaUsec) { advanceTo(nowUsec + deltaUsec); }
    void advanceByMs(uint64_t deltaMs) { advanceByUsec(deltaMs * 1000); }

    std::size_t pendingLiveCount() const {
        auto copy = pq;
        std::size_t n = 0;
        while (!copy.empty()) {
            if (!*copy.top().cancelled) {
                ++n;
            }
            copy.pop();
        }
        return n;
    }
};

std::string utf32ToUtf8(const std::vector<char32_t> &v) {
    std::string out;
    out.reserve(v.size());
    for (char32_t cp : v) {
        if (cp <= 0x7F) {
            out.push_back(static_cast<char>(cp));
        } else if (cp <= 0x7FF) {
            out.push_back(static_cast<char>(0xC0 | ((cp >> 6) & 0x1F)));
            out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
        } else if (cp <= 0xFFFF) {
            out.push_back(static_cast<char>(0xE0 | ((cp >> 12) & 0x0F)));
            out.push_back(static_cast<char>(0x80 | ((cp >> 6) & 0x3F)));
            out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
        } else if (cp <= 0x10FFFF) {
            out.push_back(static_cast<char>(0xF0 | ((cp >> 18) & 0x07)));
            out.push_back(static_cast<char>(0x80 | ((cp >> 12) & 0x3F)));
            out.push_back(static_cast<char>(0x80 | ((cp >> 6) & 0x3F)));
            out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
        }
    }
    return out;
}

std::vector<char32_t> utf8ToUtf32(std::string_view s) {
    std::vector<char32_t> out;
    std::size_t i = 0;
    while (i < s.size()) {
        std::size_t next = i;
        out.push_back(static_cast<char32_t>(decodeUtf8Codepoint(s, i, next)));
        i = next;
    }
    return out;
}

class MockClientContext final : public InputContext {
public:
    MockClientContext(InputContextManager &mgr, FocusGroup &fg, std::string fe,
                      std::string prog, CapabilityFlags flags)
        : InputContext(mgr, prog), frontend_(std::move(fe)), program_(std::move(prog)) {
        setFocusGroup(&fg);
        setCapabilityFlags(flags);
        created();
    }
    ~MockClientContext() override { destroy(); }

    const char *frontend() const override { return frontend_.c_str(); }

    std::string textUtf8() const { return utf32ToUtf8(buf); }
    uint32_t cursorScalar() const { return cursor; }

    void insertText(std::string_view s) {
        auto cps = utf8ToUtf32(s);
        buf.insert(buf.begin() + static_cast<std::ptrdiff_t>(cursor), cps.begin(), cps.end());
        cursor += static_cast<uint32_t>(cps.size());
    }

    void backspaceOne() {
        if (cursor > 0) {
            buf.erase(buf.begin() + static_cast<std::ptrdiff_t>(cursor - 1));
            --cursor;
        }
    }

    void pushSurrounding(SmartKeyAddon &addon) {
        surroundingText().setText(textUtf8(), static_cast<int>(cursor),
                                  static_cast<int>(cursor));
        SmartKeyProtocolSimPeer::surroundingUpdated(addon, this);
    }

    void clearBuffer() {
        buf.clear();
        cursor = 0;
        surroundingText().invalidate();
        forwardedBsCount = 0;
        deleteCalls = 0;
        commitCalls = 0;
        lastDeleteLen = 0;
    }

    void setCursor(uint32_t c) {
        assert(c <= buf.size());
        cursor = c;
    }

    std::vector<char32_t> buf;
    uint32_t cursor = 0;
    bool dropDeleteSurrounding = false;
    bool dropForwardKey = false;
    bool autoSyncSurrounding = false;
    SmartKeyAddon *syncAddon = nullptr;
    uint32_t forwardedBsCount = 0;
    uint32_t deleteCalls = 0;
    uint32_t commitCalls = 0;
    uint32_t lastDeleteLen = 0;
    uint32_t preeditCalls = 0;
    std::string lastCommit;

protected:
    void commitStringImpl(const std::string &text) override {
        ++commitCalls;
        lastCommit = text;
        insertText(text);
        if (autoSyncSurrounding && syncAddon != nullptr) {
            pushSurrounding(*syncAddon);
        }
    }

    void deleteSurroundingTextImpl(int offset, unsigned int size) override {
        ++deleteCalls;
        lastDeleteLen = size;
        assert(offset <= 0);
        const uint32_t del = size;
        if (dropDeleteSurrounding) {
            return;
        }
        assert(del <= cursor);
        const uint32_t start = cursor - del;
        buf.erase(buf.begin() + static_cast<std::ptrdiff_t>(start),
                  buf.begin() + static_cast<std::ptrdiff_t>(cursor));
        cursor = start;
    }

    void forwardKeyImpl(const ForwardKeyEvent &key) override {
        if (dropForwardKey) {
            return;
        }
        if (!key.isRelease() && key.rawKey().sym() == FcitxKey_BackSpace) {
            ++forwardedBsCount;
            backspaceOne();
        }
    }

    void updatePreeditImpl() override {
        ++preeditCalls;
    }

private:
    std::string frontend_;
    std::string program_;
};

struct Harness {
    ScopedTempEnv env;
    VirtualClock clock;
    InputContextManager icMgr;
    FocusGroup focusGroup;
    std::string activeIm = "keyboard-us";
    std::string activeLang = "en";
    std::unique_ptr<SmartKeyAddon> addon;

    explicit Harness(std::string_view rulesToml = "") : focusGroup("sim-display", icMgr) {
        if (!rulesToml.empty()) {
            env.writeRulesToml(rulesToml);
        }
        AddonHostHooks hooks;
        hooks.icManager = &icMgr;
        hooks.nowMs = [this]() { return clock.nowMs(); };
        hooks.nowUsec = [this]() { return clock.nowUsec; };
        hooks.hasTimer = []() { return true; };
        hooks.scheduleTimer = [this](uint64_t delay, std::function<void()> cb) {
            return clock.schedule(delay, std::move(cb));
        };
        hooks.inputMethod = [this](InputContext *) { return activeIm; };
        hooks.inputMethodLangCode = [this](InputContext *) { return activeLang; };
        addon = std::make_unique<SmartKeyAddon>(nullptr, std::move(hooks));
        assert(SmartKeyProtocolSimPeer::engine(*addon) != nullptr);
    }

    void sendKey(MockClientContext &ic, Key key, bool isRelease = false) {
        KeyEvent ev(&ic, key, isRelease, static_cast<int>(clock.nowMs()));
        SmartKeyProtocolSimPeer::keyEvent(*addon, ev);
        if (!ev.filtered()) {
            SmartKeyProtocolSimPeer::postKeyEvent(*addon, ev);
            if (!isRelease) {
                const uint32_t cp = Key::keySymToUnicode(key.sym());
                if (key.sym() == FcitxKey_BackSpace) {
                    ic.backspaceOne();
                } else if (cp >= 0x20 && cp != 0x7F && !key.states().test(KeyState::Ctrl) &&
                           !key.states().test(KeyState::Alt)) {
                    ic.insertText(std::string(1, static_cast<char>(cp)));
                }
            }
        }
    }

    void typeAscii(MockClientContext &ic, std::string_view text, uint64_t gapUsec = 20'000) {
        for (char c : text) {
            const KeySym sym = (c == ' ') ? FcitxKey_space : static_cast<KeySym>(c);
            sendKey(ic, Key(sym));
            clock.advanceByUsec(gapUsec);
        }
    }

    void sendBs(MockClientContext &ic) {
        sendKey(ic, Key(FcitxKey_BackSpace, KeyStates(), 22));
    }

    void sendCommit(MockClientContext &ic, const std::string &text) {
        CommitStringEvent ev(text, &ic);
        SmartKeyProtocolSimPeer::commitString(*addon, ev);
        ic.insertText(text);
    }
};

std::string sessionMode(SmartKeyState *st) {
    SmartKeySessionSnapshot snap{};
    if (st == nullptr || !smartkey_session_debug_snapshot(st->session(), &snap) ||
        snap.mode_utf8 == nullptr) {
        return {};
    }
    return std::string(snap.mode_utf8);
}

void testRf2DelayedCommitAndDestroyUnderAsan() {
    Harness h;
    // Wayland v2 unsynced: "teh " triggers forwardKey(BS)*3 + 15000us delayed commit("the ").
    const CapabilityFlags wlFlags{CapabilityFlag::SurroundingText};
    {
        MockClientContext ic(h.icMgr, h.focusGroup, "wayland_v2", "org.gnome.TextEditor", wlFlags);
        ic.focusIn();
        h.typeAscii(ic, "teh");
        assert(ic.textUtf8() == "teh");
        h.sendKey(ic, Key(FcitxKey_space));
        auto *st = SmartKeyProtocolSimPeer::state(*h.addon, &ic);
        assert(st != nullptr && st->hasPendingDelayedCommit());
        assert(ic.forwardedBsCount == 3);
        assert(ic.textUtf8() == "");

        // Follow-up keystroke at t + 14999 us flushes synchronously with zero duplication.
        h.clock.advanceByUsec(14'999);
        assert(st->hasPendingDelayedCommit());
        h.sendKey(ic, Key(FcitxKey_a));
        assert(!st->hasPendingDelayedCommit());
        assert(ic.textUtf8() == "the a");
        h.clock.advanceByUsec(100);
        assert(ic.textUtf8() == "the a");
    }
    {
        MockClientContext ic(h.icMgr, h.focusGroup, "wayland_v2", "org.gnome.TextEditor", wlFlags);
        ic.focusIn();
        h.typeAscii(ic, "teh");
        h.sendKey(ic, Key(FcitxKey_space));
        auto *st = SmartKeyProtocolSimPeer::state(*h.addon, &ic);
        assert(st->hasPendingDelayedCommit());

        // Advance past 15000 us -> timer fires and commits "the ".
        h.clock.advanceByUsec(15'001);
        assert(!st->hasPendingDelayedCommit());
        assert(ic.textUtf8() == "the ");
    }
    // Destroy MockClientContext at t + 7000 us with BOTH 15ms delayed commit AND 5ms pacer pending.
    {
        h.activeIm = "lotus";
        h.activeLang = "";
        auto ic = std::make_unique<MockClientContext>(
            h.icMgr, h.focusGroup, "wayland_v2", "org.gnome.TextEditor", wlFlags);
        ic->focusIn();
        auto *st = SmartKeyProtocolSimPeer::state(*h.addon, ic.get());
        SmartKeyAction act{};
        act.kind = SMARTKEY_ACTION_REPLACE;
        act.delete_chars = 3;
        const std::string rep = "the ";
        act.insert_utf8 = rep.c_str();
        act.insert_byte_len = static_cast<uint32_t>(rep.size());
        ic->insertText("teh");
        SmartKeyProtocolSimPeer::applyDeleteAndCommit(*h.addon, ic.get(), st, act);
        st->enqueuePacedKey(Key(FcitxKey_a, KeyStates(), 38), 10);
        SmartKeyProtocolSimPeer::scheduleNextPacedKey(*h.addon, ic.get(), st);
        assert(st->hasPendingDelayedCommit() && st->hasPacedKeys());
        assert(h.clock.pendingLiveCount() == 2);

        h.clock.advanceByUsec(7'000);
        SmartKeyProtocolSimPeer::destroyContext(*h.addon, ic.get());
        ic.reset();
        h.clock.advanceByUsec(20'000);
        assert(h.clock.pendingLiveCount() == 0);
    }
    std::cout << "[PASS] RF-2 delayed_commit_cancelled_on_ic_destroy_and_fast_followup_under_asan\n";
}

void testRf3DbusMissingOrderFixAndDroppedDelete() {
    Harness h;
    // GTK4-like DBus: missing KeyEventOrderFix + invalid SurroundingText -> BYPASS, no duplication.
    {
        const CapabilityFlags gtk4NoSurround{0x4000000020ULL};
        MockClientContext ic(h.icMgr, h.focusGroup, "dbus", "", gtk4NoSurround);
        ic.focusIn();
        const char *reason = nullptr;
        assert(SmartKeyProtocolSimPeer::classify(*h.addon, &ic, &reason) == SMARTKEY_PROFILE_BYPASS);
        assert(reason != nullptr && std::string_view(reason) == "dbus-no-surrounding-text");
        h.typeAscii(ic, "teh ");
        assert(ic.textUtf8() == "teh ");
        assert(ic.textUtf8().find("theteh") == std::string::npos);
    }
    // DBus with valid SurroundingText but dropDeleteSurrounding=true -> latches surroundingUntrusted.
    {
        const CapabilityFlags dbusFlags{CapabilityFlag::SurroundingText,
                                        CapabilityFlag::KeyEventOrderFix};
        MockClientContext ic(h.icMgr, h.focusGroup, "dbus", "org.gnome.TextEditor", dbusFlags);
        ic.dropDeleteSurrounding = true;
        ic.focusIn();
        h.typeAscii(ic, "teh");
        ic.pushSurrounding(*h.addon);
        h.sendKey(ic, Key(FcitxKey_space));
        assert(ic.deleteCalls == 1);
        ic.pushSurrounding(*h.addon);
        auto *st = SmartKeyProtocolSimPeer::state(*h.addon, &ic);
        assert(st->isSurroundingUntrusted());
        assert(ic.textUtf8() == "tehthe ");
    }
    // kMaxStaleEchoes = 4 and kMaxUnansweredDeletes = 3 boundaries.
    {
        SurroundingSyncTracker sync{};
        static_assert(SurroundingSyncTracker::kMaxStaleEchoes == 4);
        static_assert(SurroundingSyncTracker::kMaxUnansweredDeletes == 3);
        sync.markSurroundingUpdated();
        sync.armDeleteCheck("teh", 3, 3, "the ");
        for (uint32_t i = 1; i < SurroundingSyncTracker::kMaxStaleEchoes; ++i) {
            assert(sync.verifyPendingDelete("teh", 3, 3) == DeleteCheckVerdict::StalePreCommit);
        }
        assert(sync.verifyPendingDelete("teh", 3, 3) == DeleteCheckVerdict::Inconclusive);
        assert(!sync.surroundingUntrusted);

        sync.resetTrust();
        sync.markSurroundingUpdated();
        for (uint32_t i = 0; i < SurroundingSyncTracker::kMaxUnansweredDeletes; ++i) {
            sync.checkUnansweredBeforeDelete(true);
            assert(!sync.surroundingUntrusted);
            sync.armDeleteCheck("teh", 3, 3, "the ");
        }
        sync.checkUnansweredBeforeDelete(true);
        assert(sync.surroundingUntrusted);
    }
    std::cout << "[PASS] RF-3 dbus_missing_key_order_fix_and_dropped_delete_latches_untrusted\n";
}

void testSelfReplaceResetGuard150Ms() {
    Harness h;
    const CapabilityFlags xcbFlags{CapabilityFlag::SurroundingText};
    MockClientContext ic(h.icMgr, h.focusGroup, "xcb", "org.gnome.TextEditor", xcbFlags);
    ic.focusIn();
    h.typeAscii(ic, "teh ");
    auto *st = SmartKeyProtocolSimPeer::state(*h.addon, &ic);
    assert(ic.textUtf8() == "the ");
    assert(sessionMode(st) == "JustAutocorrected");

    // Reset at t + 140 ms is ignored -> 2-step BackSpace undo still restores "teh".
    h.clock.advanceByMs(120); // total 140 ms since replacement (typeAscii advanced 20 ms)
    SmartKeyProtocolSimPeer::icReset(*h.addon, &ic);
    assert(sessionMode(st) == "JustAutocorrected");
    h.sendBs(ic); // step 1: peels space
    h.sendBs(ic); // step 2: restores "teh"
    assert(ic.textUtf8() == "teh");

    // Fresh replacement, then reset at t + 160 ms clears undo state.
    ic.clearBuffer();
    h.clock.advanceByMs(200);
    SmartKeyProtocolSimPeer::icReset(*h.addon, &ic);
    h.typeAscii(ic, "adn");
    h.sendKey(ic, Key(FcitxKey_space));
    assert(sessionMode(st) == "JustAutocorrected");
    h.clock.advanceByMs(160);
    SmartKeyProtocolSimPeer::icReset(*h.addon, &ic);
    assert(sessionMode(st) == "Idle");
    std::cout << "[PASS] SelfReplaceResetGuard 150ms (140ms ignored vs 160ms reset)\n";
}

void testReconcileSurroundingWindows() {
    // Direct session guard checks for 80ms EN, 180ms EditingRestored, and 400ms VI Lotus.
    Harness h;
    const CapabilityFlags xcbFlags{CapabilityFlag::SurroundingText};
    MockClientContext ic(h.icMgr, h.focusGroup, "xcb", "org.gnome.TextEditor", xcbFlags);
    ic.focusIn();
    auto *st = SmartKeyProtocolSimPeer::state(*h.addon, &ic);

    // 80 ms EN guard on JustAutocorrected
    h.typeAscii(ic, "adn");
    h.sendKey(ic, Key(FcitxKey_space));
    assert(sessionMode(st) == "JustAutocorrected");
    ic.surroundingText().setText("unrelated cursor", 16, 16);
    h.clock.advanceByMs(70);
    SmartKeyProtocolSimPeer::surroundingUpdated(*h.addon, &ic);
    assert(sessionMode(st) == "JustAutocorrected");
    h.clock.advanceByMs(20); // t + 90 ms > 80 ms
    SmartKeyProtocolSimPeer::surroundingUpdated(*h.addon, &ic);
    assert(sessionMode(st) == "Idle");

    // 180 ms guard on EditingRestored
    {
        Harness h2;
        MockClientContext ic2(h2.icMgr, h2.focusGroup, "xcb", "org.gnome.TextEditor", xcbFlags);
        ic2.focusIn();
        auto *st2 = SmartKeyProtocolSimPeer::state(*h2.addon, &ic2);
        h2.typeAscii(ic2, "teh");
        h2.sendKey(ic2, Key(FcitxKey_space));
        h2.sendBs(ic2);
        h2.sendBs(ic2);
        assert(sessionMode(st2) == "EditingRestored");
        ic2.surroundingText().setText("other", 5, 5);
        h2.clock.advanceByMs(150);
        SmartKeyProtocolSimPeer::surroundingUpdated(*h2.addon, &ic2);
        assert(sessionMode(st2) == "EditingRestored");
        h2.clock.advanceByMs(40); // t + 190 ms > 180 ms
        SmartKeyProtocolSimPeer::surroundingUpdated(*h2.addon, &ic2);
        assert(sessionMode(st2) == "Idle");
    }

    // 400 ms guard on VI Lotus composing
    h.activeIm = "lotus";
    h.activeLang = "";
    ic.clearBuffer();
    h.clock.advanceByMs(500);
    h.typeAscii(ic, "vieet", 5'000);
    smartkey_session_set_lotus_composing(st->session(), true);
    ic.surroundingText().setText("jumped", 6, 6);
    st->clearLotusBurst();
    h.clock.advanceByMs(350);
    SmartKeyProtocolSimPeer::surroundingUpdated(*h.addon, &ic);
    assert(sessionMode(st) != "Idle");
    h.clock.advanceByMs(80); // > 400 ms
    SmartKeyProtocolSimPeer::surroundingUpdated(*h.addon, &ic);
    assert(sessionMode(st) == "Idle");
    std::cout << "[PASS] reconcile_surrounding windows (80ms EN / 180ms EditingRestored / 400ms VI)\n";
}

void testLotusPacerAndEchoBridge() {
    Harness h;
    h.activeIm = "lotus";
    h.activeLang = "";
    const CapabilityFlags wlFlags{CapabilityFlag::SurroundingText};
    MockClientContext ic(h.icMgr, h.focusGroup, "wayland_v2", "org.gnome.TextEditor", wlFlags);
    ic.focusIn();
    auto *st = SmartKeyProtocolSimPeer::state(*h.addon, &ic);

    // Same-batch pacing: <= 2 ms queues and replays after 5000 us.
    h.sendKey(ic, Key(FcitxKey_a, KeyStates(), 38));
    h.clock.advanceByMs(1);
    h.sendKey(ic, Key(FcitxKey_s, KeyStates(), 39));
    assert(st->hasPacedKeys());
    h.clock.advanceByUsec(5'000);
    assert(!st->hasPacedKeys());

    // Queue cap = 32
    st->cancelPacedKeys();
    for (std::size_t i = 0; i < LotusSameBatchPacer::kMaxQueueLen; ++i) {
        st->enqueuePacedKey(Key(FcitxKey_d, KeyStates(), 40), static_cast<int>(i));
    }
    assert(st->isPacedQueueFull());
    // Overflow past 32 drains safely, and focusOut mid-pace cancels remaining queued keys.
    h.sendKey(ic, Key(FcitxKey_f, KeyStates(), 41));
    assert(ic.hasFocus());
    ic.focusOut();
    SmartKeyProtocolSimPeer::focusOut(*h.addon, &ic);
    assert(!st->hasPacedKeys());
    h.clock.advanceByMs(20);
    assert(!st->hasPacedKeys());
    ic.focusIn();
    assert(ic.hasFocus());

    // 45/30 ms echo-BackSpace swallowed vs >= 46 ms user BackSpace passed through, plus Pause re-arm.
    auto sendPreOnly = [&](Key key) {
        KeyEvent ev(&ic, key, false, static_cast<int>(h.clock.nowMs()));
        SmartKeyProtocolSimPeer::keyEvent(*h.addon, ev);
    };
    st->armLotusBurst(h.clock.nowMs());
    h.clock.advanceByMs(20); // <= 45 ms -> swallowed
    sendPreOnly(Key(FcitxKey_BackSpace, KeyStates(), 22));
    assert(st->takeSuppressPostKey());
    h.clock.advanceByMs(25); // <= 30 ms chain -> swallowed
    sendPreOnly(Key(FcitxKey_BackSpace, KeyStates(), 22));
    assert(st->takeSuppressPostKey());
    sendPreOnly(Key(FcitxKey_Pause)); // re-arms echo window by 30 ms
    assert(st->takeSuppressPostKey());
    h.clock.advanceByMs(46); // >= 46 ms -> user BackSpace passed through
    sendPreOnly(Key(FcitxKey_BackSpace, KeyStates(), 22));
    assert(!st->takeSuppressPostKey());

    // pendingPostBoundaryChars queued during active burst and replayed on CommitStringEvent.
    st->resetLotusTracking();
    sendPreOnly(Key(FcitxKey_space)); // Lotus filters boundary to run burst commit
    assert(st->hasPendingBoundary());
    sendPreOnly(Key(FcitxKey_t, KeyStates(), 28));
    sendPreOnly(Key(FcitxKey_i, KeyStates(), 31));
    assert(st->postBoundaryQueueLen() == 2);
    h.sendCommit(ic, "xin ");
    assert(st->postBoundaryQueueLen() == 0);
    assert(!st->hasPendingBoundary());
    std::cout << "[PASS] LotusSameBatchPacer (2ms/5000us/cap=32) & LotusBridgeTracker (45/30ms/Pause/replay)\n";
}


void testTraceLogger0700AndBypassZeroLineAndMultibyteUtf32() {
    Harness h("[diagnostics]\ntrace_log = true\n");
    const CapabilityFlags wlFlags{CapabilityFlag::SurroundingText};

    // 1. BYPASS app (terminal) emits zero trace lines.
    {
        MockClientContext term(h.icMgr, h.focusGroup, "wayland_v2", "com.mitchellh.ghostty", wlFlags);
        term.focusIn();
        h.typeAscii(term, "teh ");
        assert(term.textUtf8() == "teh ");
        assert(h.env.readTraceLogs().empty());
    }

    // 2. Prose app emits trace lines inside a 0700 dir with 0600 file permissions.
    {
        MockClientContext ed(h.icMgr, h.focusGroup, "wayland_v2", "org.gnome.TextEditor", wlFlags);
        ed.focusIn();
        h.typeAscii(ed, "teh ");
        const std::string logs = h.env.readTraceLogs();
        assert(!logs.empty());
        assert(logs.find("\"ev\":\"pre_key\"") != std::string::npos);

        const auto logDir = h.env.state / "smartkey" / "logs";
        struct stat stDir{};
        assert(::lstat(logDir.c_str(), &stDir) == 0 && S_ISDIR(stDir.st_mode));
        assert((stDir.st_mode & 0777) == 0700);
        for (const auto &entry : std::filesystem::directory_iterator(logDir)) {
            struct stat stFile{};
            assert(::lstat(entry.path().c_str(), &stFile) == 0 && S_ISREG(stFile.st_mode));
            assert((stFile.st_mode & 0777) == 0600);
        }
    }

    // 3. Multi-byte Vietnamese + 4-byte emoji UTF-32 cursor delete verification + keycode 10..21 echo.
    {
        MockClientContext vi(h.icMgr, h.focusGroup, "wayland_v2", "org.gnome.TextEditor", wlFlags);
        vi.focusIn();
        vi.insertText("xin chào 😀 tiếng Việt");
        assert(vi.cursorScalar() == countUtf8Chars(vi.textUtf8()));
        auto *st = SmartKeyProtocolSimPeer::state(*h.addon, &vi);
        assert(st != nullptr);
        st->markSurroundingUpdated();
        const std::string pre = "😀 cần tieegns";
        const uint32_t preCursor = countUtf8Chars(pre);
        st->armSurroundingDeleteCheck(pre, preCursor, 7, "tiếng ");
        assert(st->verifyPendingSurroundingDelete("😀 cần tiếng ", preCursor - 7 + 6,
                                                  preCursor - 7 + 6) ==
               DeleteCheckVerdict::Confirmed);

        h.activeIm = "lotus";
        h.activeLang = "";
        st->armLotusBurst(h.clock.nowMs());
        KeyEvent echoEv(&vi, Key(FcitxKey_o, KeyStates(), 10), false,
                        static_cast<int>(h.clock.nowMs()));
        SmartKeyProtocolSimPeer::keyEvent(*h.addon, echoEv);
        SmartKeyProtocolSimPeer::postKeyEvent(*h.addon, echoEv);
        assert(!st->takeSuppressPostKey());
    }
    std::cout << "[PASS] TraceLogger 0700/0600 + BYPASS zero-line + UTF-32 Vietnamese/emoji + keycode 10..21\n";
}

void testSeededFuzz10k() {
    Harness h;
    std::mt19937_64 rng(0x5A47'B4A1'2026'1225ULL);
    const char *frontends[] = {"wayland_v2", "dbus", "xcb", "wayland_v2"};
    const char *ims[] = {"keyboard-us", "keyboard-us", "keyboard-us", "lotus"};
    const char *langs[] = {"en", "en", "en", ""};
    const char *letters = "tehadorwnsibc ";

    const auto start = std::chrono::steady_clock::now();
    constexpr int kEvents = 10'500;
    MockClientContext icWayland(h.icMgr, h.focusGroup, "wayland_v2", "org.gnome.TextEditor",
                                CapabilityFlags{CapabilityFlag::SurroundingText});
    MockClientContext icDbus(
        h.icMgr, h.focusGroup, "dbus", "org.gnome.TextEditor",
        CapabilityFlags{CapabilityFlag::SurroundingText, CapabilityFlag::KeyEventOrderFix});
    MockClientContext icXcb(h.icMgr, h.focusGroup, "xcb", "org.gnome.TextEditor",
                            CapabilityFlags{});
    MockClientContext *activeIc = &icWayland;
    activeIc->focusIn();

    for (int i = 0; i < kEvents; ++i) {
        const auto roll = rng() % 100;
        const uint64_t stepUsec = (rng() % 200) * 100 + 500; // 0.5..20.4 ms
        h.clock.advanceByUsec(stepUsec);
        if (roll < 62) {
            const char ch = letters[rng() % 14];
            h.sendKey(*activeIc, Key(ch == ' ' ? FcitxKey_space : static_cast<KeySym>(ch)));
        } else if (roll < 74) {
            h.sendBs(*activeIc);
        } else if (roll < 82) {
            activeIc->pushSurrounding(*h.addon);
        } else if (roll < 88) {
            SmartKeyProtocolSimPeer::icReset(*h.addon, activeIc);
        } else if (roll < 92) {
            h.sendKey(*activeIc, Key(FcitxKey_Pause));
        } else if (roll < 96) {
            if (h.activeIm == "lotus") {
                h.sendCommit(*activeIc, (rng() % 2 == 0) ? "abc " : "d");
            } else {
                SmartKeyProtocolSimPeer::focusOut(*h.addon, activeIc);
                activeIc->focusIn();
            }
        } else {
            const auto mode = rng() % 4;
            MockClientContext *nextIc =
                (mode == 1) ? &icDbus : (mode == 2) ? &icXcb : &icWayland;
            if (nextIc != activeIc) {
                SmartKeyProtocolSimPeer::focusOut(*h.addon, activeIc);
                activeIc = nextIc;
                activeIc->focusIn();
            }
            h.activeIm = ims[mode];
            h.activeLang = langs[mode];
            (void)frontends[mode];
            SmartKeyProtocolSimPeer::switchIm(*h.addon, activeIc);
        }
        assert(activeIc->cursorScalar() <= activeIc->buf.size());
        const std::string utf8 = activeIc->textUtf8();
        assert(countUtf8Chars(utf8) == activeIc->buf.size());
        if (activeIc->buf.size() > 256) {
            activeIc->clearBuffer();
            SmartKeyProtocolSimPeer::icReset(*h.addon, activeIc);
        }
    }
    const auto elapsedMs = std::chrono::duration_cast<std::chrono::milliseconds>(
                               std::chrono::steady_clock::now() - start)
                               .count();
    std::cout << "[PASS] Seeded fuzz (" << kEvents << " events) in " << elapsedMs << " ms\n";
    assert(elapsedMs < 1000);
}

} // namespace

int main() {
    testRf2DelayedCommitAndDestroyUnderAsan();
    testRf3DbusMissingOrderFixAndDroppedDelete();
    testSelfReplaceResetGuard150Ms();
    testReconcileSurroundingWindows();
    testLotusPacerAndEchoBridge();
    testTraceLogger0700AndBypassZeroLineAndMultibyteUtf32();
    testSeededFuzz10k();
    std::cout << "ALL protocol_sim tests PASSED.\n";
    return 0;
}
