/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

#include "smartkey_android.h"

#include <algorithm>
#include <cctype>
#include <chrono>
#include <cstdlib>
#include <filesystem>
#include <limits>
#include <sstream>
#include <system_error>
#include <utility>
#include <vector>

#include <fcitx-utils/capabilityflags.h>
#include <fcitx-utils/key.h>
#include <fcitx-utils/keysym.h>
#include <fcitx-utils/log.h>
#include <fcitx-utils/textformatflags.h>
#include <fcitx-utils/utf8.h>
#include <fcitx/candidatelist.h>
#include <fcitx/inputcontextmanager.h>
#include <fcitx/inputmethodentry.h>
#include <fcitx/inputpanel.h>
#include <fcitx/userinterfacemanager.h>

namespace fcitx::smartkey {
namespace {

uint64_t monotonicNowMs() {
    using namespace std::chrono;
    return static_cast<uint64_t>(
        duration_cast<milliseconds>(steady_clock::now().time_since_epoch()).count());
}

std::string encodeUtf8(uint32_t cp) {
    std::string out;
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
    return out;
}

uint32_t utf8CharCount(std::string_view s) {
    uint32_t count = 0;
    size_t i = 0;
    while (i < s.size()) {
        const unsigned char b = static_cast<unsigned char>(s[i]);
        size_t len = 1;
        if (b < 0x80) {
            len = 1;
        } else if ((b & 0xE0) == 0xC0) {
            len = 2;
        } else if ((b & 0xF0) == 0xE0) {
            len = 3;
        } else if ((b & 0xF8) == 0xF0) {
            len = 4;
        } else {
            ++i;
            continue;
        }
        if (i + len > s.size()) {
            break;
        }
        bool valid = true;
        for (size_t k = 1; k < len; ++k) {
            if ((static_cast<unsigned char>(s[i + k]) & 0xC0) != 0x80) {
                valid = false;
                break;
            }
        }
        if (!valid) {
            ++i;
            continue;
        }
        ++count;
        i += len;
    }
    return count;
}

std::string utf8PrefixChars(std::string_view s, uint32_t maxChars) {
    if (maxChars == 0) {
        return {};
    }
    uint32_t count = 0;
    size_t i = 0;
    for (; i < s.size(); ++i) {
        if ((static_cast<unsigned char>(s[i]) & 0xC0) != 0x80) {
            if (count == maxChars) {
                break;
            }
            ++count;
        }
    }
    return std::string(s.substr(0, i));
}

uint32_t scalarToUtf16DeleteCount(const InputContext *ic, uint32_t scalarCount,
                                    std::string_view skipSuffix = {}) {
    if (scalarCount == 0 || ic == nullptr) {
        return scalarCount;
    }
    const auto &st = ic->surroundingText();
    if (!st.isValid() || st.cursor() == 0 || st.text().empty()) {
        return scalarCount;
    }
    const std::string &text = st.text();
    const uint32_t cursor = st.cursor();

    std::vector<uint8_t> utf16Lens;
    utf16Lens.reserve(std::min<size_t>(cursor, text.size()));
    size_t pos = 0;
    while (pos < text.size() && utf16Lens.size() < cursor) {
        int charLen = 0;
        const size_t remaining = std::min<size_t>(
            text.size() - pos, static_cast<size_t>(std::numeric_limits<int>::max()));
        const uint32_t cp = fcitx_utf8_get_char_validated(
            text.data() + pos, static_cast<int>(remaining), &charLen);
        if (!fcitx::utf8::isValidChar(cp) || charLen <= 0) {
            return scalarCount;
        }
        utf16Lens.push_back(cp > 0xFFFF ? 2 : 1);
        pos += static_cast<size_t>(charLen);
    }

    if (!skipSuffix.empty() && pos >= skipSuffix.size() &&
        std::string_view(text.data(), pos).ends_with(skipSuffix)) {
        const uint32_t skipChars = utf8CharCount(skipSuffix);
        if (utf16Lens.size() >= skipChars) {
            utf16Lens.resize(utf16Lens.size() - skipChars);
        }
    }

    const size_t available = utf16Lens.size();
    const size_t take = std::min<size_t>(scalarCount, available);
    uint32_t utf16Total = scalarCount - static_cast<uint32_t>(take);
    for (size_t i = 0; i < take; ++i) {
        utf16Total += utf16Lens[available - 1 - i];
    }
    return utf16Total;
}

void deleteSurroundingScalarChars(InputContext *ic, uint32_t scalarCount,
                                  std::string_view skipSuffix = {}) {
    if (ic == nullptr || scalarCount == 0 ||
        !ic->capabilityFlags().test(CapabilityFlag::SurroundingText)) {
        return;
    }
    const uint32_t utf16Count = scalarToUtf16DeleteCount(ic, scalarCount, skipSuffix);
    if (utf16Count == 0 ||
        utf16Count > static_cast<uint32_t>(std::numeric_limits<int>::max())) {
        return;
    }
    ic->deleteSurroundingText(-static_cast<int>(utf16Count), utf16Count);
}

std::filesystem::path resolveXdgDir(uint8_t kind, bool ensurePrivate) {
    char *resolved = smartkey_resolve_xdg_dir(kind, ensurePrivate);
    if (resolved == nullptr) {
        return {};
    }
    std::filesystem::path dir(resolved);
    smartkey_string_free(resolved);
    return dir;
}

std::filesystem::path resolveConfigDir() {
    return resolveXdgDir(SMARTKEY_XDG_CONFIG, true);
}

std::filesystem::path resolveStateLogDir() {
    const auto stateDir = resolveXdgDir(SMARTKEY_XDG_STATE, true);
    if (stateDir.empty()) {
        return {};
    }
    return stateDir / "logs";
}

std::filesystem::path resolveUserDataDir() {
    return resolveXdgDir(SMARTKEY_XDG_DATA, false);
}

std::string buildDictSearchDirs() {
    std::vector<std::string> dirs;
    const auto userDataDir = resolveUserDataDir();
    if (!userDataDir.empty()) {
        dirs.push_back((userDataDir / "dicts").string());
    }

    if (const char *xdgDirs = std::getenv("XDG_DATA_DIRS");
        xdgDirs != nullptr && xdgDirs[0] != '\0') {
        std::stringstream ss(xdgDirs);
        std::string segment;
        while (std::getline(ss, segment, ':')) {
            if (!segment.empty()) {
                dirs.push_back((std::filesystem::path(segment) / "smartkey" / "dicts").string());
            }
        }
    }

    std::string joined;
    for (size_t i = 0; i < dirs.size(); ++i) {
        if (i > 0) {
            joined.push_back(':');
        }
        joined.append(dirs[i]);
    }
    return joined;
}

bool decodeKeyEvent(const KeyEvent &keyEvent, bool &isShortcutReset,
                    uint8_t &keyKind, uint32_t &codepoint) {
    isShortcutReset = false;
    keyKind = SMARTKEY_KEY_CHAR;
    codepoint = 0;

    const Key key = keyEvent.rawKey().sym() != FcitxKey_None ? keyEvent.rawKey() : keyEvent.key();
    if (key.isModifier() || keyEvent.key().isModifier()) {
        return false;
    }

    const auto mods = key.states();
    const bool hasCtrl = mods.test(KeyState::Ctrl);
    const bool hasAltOrSuper = mods.testAny(KeyStates{
        KeyState::Alt, KeyState::Super, KeyState::Super2,
        KeyState::Hyper, KeyState::Hyper2, KeyState::Meta});

    if (key.sym() == FcitxKey_BackSpace && hasCtrl && !hasAltOrSuper) {
        keyKind = SMARTKEY_KEY_CTRL_BACKSPACE;
        return true;
    }
    if (hasCtrl || hasAltOrSuper) {
        isShortcutReset = true;
        return true;
    }
    if (key.sym() == FcitxKey_BackSpace) {
        keyKind = SMARTKEY_KEY_BACKSPACE;
        return true;
    }
    if (key.sym() == FcitxKey_Return || key.sym() == FcitxKey_KP_Enter) {
        keyKind = SMARTKEY_KEY_ENTER;
        return true;
    }
    if (key.sym() == FcitxKey_Tab ||
        key.sym() == FcitxKey_ISO_Left_Tab ||
        key.sym() == FcitxKey_KP_Tab) {
        keyKind = SMARTKEY_KEY_TAB;
        return true;
    }
    if (key.sym() == FcitxKey_KP_Space) {
        keyKind = SMARTKEY_KEY_CHAR;
        codepoint = ' ';
        return true;
    }
    if (key.isCursorMove() || key.sym() == FcitxKey_Delete ||
        key.sym() == FcitxKey_KP_Delete ||
        key.sym() == FcitxKey_Insert ||
        key.sym() == FcitxKey_Escape) {
        keyKind = SMARTKEY_KEY_NAV_OR_CLICK;
        return true;
    }

    const uint32_t cp = Key::keySymToUnicode(key.sym());
    if (cp < 0x20 || cp == 0x7F) {
        return false;
    }
    keyKind = SMARTKEY_KEY_CHAR;
    codepoint = cp;
    return true;
}

class SmartKeyCandidateWord final : public CandidateWord {
public:
    SmartKeyCandidateWord(SmartKeyAndroidEngine *engine, Text text, std::string word)
        : CandidateWord(std::move(text)), engine_(engine), word_(std::move(word)) {}

    void select(InputContext *ic) const override {
        if (engine_ != nullptr && ic != nullptr) {
            engine_->onCandidateSelected(ic, word_);
        }
    }

private:
    SmartKeyAndroidEngine *engine_;
    std::string word_;
};

std::string upperAscii(std::string_view s) {
    std::string out(s);
    std::transform(out.begin(), out.end(), out.begin(),
                   [](unsigned char c) { return static_cast<char>(std::toupper(c)); });
    return out;
}

std::string displayLanguageName(std::string_view lang) {
    if (lang == "en") {
        return "English (SmartKey)";
    }
    if (lang == "vi") {
        return "Vietnamese (SmartKey)";
    }
    if (lang == "es") {
        return "Spanish (SmartKey)";
    }
    if (lang == "fr") {
        return "French (SmartKey)";
    }
    return upperAscii(lang) + " (SmartKey)";
}

std::string readSessionPreedit(const SmartKeySessionHandle *session,
                               const SmartKeyEngineHandle *engine) {
    if (session == nullptr || engine == nullptr) {
        return {};
    }
    char buf[512]{};
    const uint32_t len = smartkey_session_get_composing_preedit(session, engine, buf, sizeof(buf));
    if (len == 0) {
        return {};
    }
    return std::string(buf, len);
}

std::string readSessionFlush(const SmartKeySessionHandle *session,
                             const SmartKeyEngineHandle *engine) {
    if (session == nullptr || engine == nullptr) {
        return {};
    }
    char buf[512]{};
    const uint32_t len = smartkey_session_get_composing_flush(session, engine, buf, sizeof(buf));
    if (len == 0) {
        return {};
    }
    return std::string(buf, len);
}

} // namespace

SmartKeyAndroidEngine::SmartKeyAndroidEngine(Instance *instance)
    : instance_(instance) {
    reloadConfig();

    std::error_code ec;
    const auto cfgDir = resolveConfigDir();
    std::string rulesPath;
    std::string statePath;
    if (!cfgDir.empty()) {
        std::filesystem::create_directories(cfgDir, ec);
        rulesPath = (cfgDir / "rules.toml").string();
        statePath = (cfgDir / "learner_state.json").string();
    }
    const auto logDir = resolveStateLogDir();
    if (!logDir.empty()) {
        std::filesystem::create_directories(logDir, ec);
    }

    const std::string dictDirs = buildDictSearchDirs();
    engine_ = smartkey_engine_new_with_dict_dirs(
        dictDirs.c_str(),
        rulesPath.empty() ? nullptr : rulesPath.c_str(),
        statePath.empty() ? nullptr : statePath.c_str(),
        SMARTKEY_PRESET_BALANCED);
    if (engine_ == nullptr) {
        FCITX_ERROR() << "SmartKey Android failed to initialize engine (dicts=" << dictDirs
                      << ", rules=" << (rulesPath.empty() ? "<in-memory>" : rulesPath) << ")";
    } else {
        engineCell_->store(engine_, std::memory_order_release);
        smartkey_engine_set_flush_policy(engine_, SMARTKEY_FLUSH_DEFERRED);
        if (!logDir.empty()) {
            smartkey_engine_set_log_dir(engine_, logDir.c_str());
        }
        syncEnabledFromEngine();
        applyEngineOptions();
        refreshComposers();
        FCITX_INFO() << "SmartKey Android loaded (dicts=" << dictDirs
                     << ", rules=" << (rulesPath.empty() ? "<in-memory>" : rulesPath) << ")";
    }

    if (instance_ != nullptr) {
        instance_->inputContextManager().registerProperty("smartkeyAndroidState", &factory_);
    }
}

SmartKeyAndroidEngine::~SmartKeyAndroidEngine() {
    if (engineCell_) {
        engineCell_->store(nullptr, std::memory_order_release);
    }
    if (factory_.registered()) {
        factory_.unregister();
    }
    if (engine_ != nullptr) {
        smartkey_engine_flush_now(engine_);
        smartkey_engine_free(engine_);
        engine_ = nullptr;
    }
}

void SmartKeyAndroidEngine::syncEnabledFromEngine() {
    if (engine_ == nullptr) {
        return;
    }
    const bool engineEnabled = smartkey_engine_is_enabled(engine_);
    if (*config_.enabled != engineEnabled) {
        config_.enabled.setValue(engineEnabled);
    }
}

void SmartKeyAndroidEngine::applyEngineOptions() {
    if (engine_ == nullptr) {
        return;
    }
    uint8_t w2uMode = SMARTKEY_W2U_NON_START;
    switch (*config_.viW2U) {
    case ViW2UMode::Everywhere:
        w2uMode = SMARTKEY_W2U_EVERYWHERE;
        break;
    case ViW2UMode::Disabled:
        w2uMode = SMARTKEY_W2U_DISABLED;
        break;
    case ViW2UMode::NonStart:
    default:
        w2uMode = SMARTKEY_W2U_NON_START;
        break;
    }
    smartkey_engine_set_vi_options(
        engine_,
        *config_.viModernTone,
        *config_.viFreeMarking,
        *config_.viAutoRestoreNonVn,
        true,
        true,
        w2uMode,
        *config_.viBracketTransform);
}

void SmartKeyAndroidEngine::refreshComposers() {
    composers_.clear();
    composers_.emplace("en", std::make_unique<DirectComposer>("en"));
    if (engine_ == nullptr) {
        return;
    }
    if (smartkey_engine_has_vi_pack(engine_)) {
        composers_.emplace("vi", std::make_unique<VietnameseTelexComposer>());
    }
    char buf[512]{};
    smartkey_engine_get_data_langs(engine_, buf, sizeof(buf));
    std::stringstream ss(buf);
    std::string lang;
    while (std::getline(ss, lang, '\n')) {
        if (!lang.empty() && composers_.find(lang) == composers_.end()) {
            composers_.emplace(lang, std::make_unique<DirectComposer>(lang));
        }
    }
}

std::vector<InputMethodEntry> SmartKeyAndroidEngine::listInputMethods() {
    std::vector<InputMethodEntry> entries;
    std::vector<std::string> langs;
    langs.emplace_back("en");

    if (engine_ != nullptr) {
        if (smartkey_engine_has_vi_pack(engine_)) {
            langs.emplace_back("vi");
        }
        char buf[512]{};
        smartkey_engine_get_data_langs(engine_, buf, sizeof(buf));
        std::stringstream ss(buf);
        std::string lang;
        while (std::getline(ss, lang, '\n')) {
            if (!lang.empty() && std::find(langs.begin(), langs.end(), lang) == langs.end()) {
                langs.push_back(lang);
            }
        }
    }

    for (const auto &lang : langs) {
        InputMethodEntry entry("smartkey-" + lang, displayLanguageName(lang), lang, "smartkey");
        entry.setLabel(upperAscii(lang))
            .setIcon("input-keyboard")
            .setConfigurable(true);
        entries.emplace_back(std::move(entry));
    }
    return entries;
}

void SmartKeyAndroidEngine::reloadConfig() {
    readAsIni(config_, ConfPath);
    if (engine_ != nullptr) {
        smartkey_engine_flush_now(engine_);
        smartkey_engine_reload_dicts(engine_);
        syncEnabledFromEngine();
        applyEngineOptions();
        refreshComposers();
    }
}

void SmartKeyAndroidEngine::save() {
    safeSaveAsIni(config_, ConfPath);
}

void SmartKeyAndroidEngine::setConfig(const RawConfig &config) {
    const bool prevEnabled = *config_.enabled;
    const bool hasExplicitEnabled = (config.get("Enabled") != nullptr);
    config_.load(config, true);
    safeSaveAsIni(config_, ConfPath);
    if (engine_ != nullptr && hasExplicitEnabled && *config_.enabled != prevEnabled) {
        smartkey_engine_set_enabled(engine_, *config_.enabled);
    }
    applyEngineOptions();
}

uint8_t SmartKeyAndroidEngine::classifyContextProfile(const InputContext *ic) const {
    if (ic == nullptr || engine_ == nullptr) {
        return SMARTKEY_PROFILE_BYPASS;
    }
    const auto flags = ic->capabilityFlags();
    uint32_t hints = SMARTKEY_FIELD_HINT_NONE;
    if (flags.testAny(CapabilityFlags{CapabilityFlag::Password, CapabilityFlag::Sensitive})) {
        hints |= SMARTKEY_FIELD_HINT_PASSWORD;
    }
    if (flags.test(CapabilityFlag::Email)) {
        hints |= SMARTKEY_FIELD_HINT_EMAIL;
    }
    if (flags.test(CapabilityFlag::Url)) {
        hints |= SMARTKEY_FIELD_HINT_URL;
    }
    if (flags.testAny(CapabilityFlags{
            CapabilityFlag::Number, CapabilityFlag::Digit,
            CapabilityFlag::Dialable, CapabilityFlag::Disable})) {
        hints |= SMARTKEY_FIELD_HINT_NUMBER;
    }
    if (flags.test(CapabilityFlag::NoSpellCheck)) {
        hints |= SMARTKEY_FIELD_HINT_NO_SPELLCHECK;
    }
    if (flags.test(CapabilityFlag::Terminal)) {
        hints |= SMARTKEY_FIELD_HINT_TERMINAL;
    }
    if (flags.test(CapabilityFlag::Name)) {
        hints |= SMARTKEY_FIELD_HINT_PERSONAL_NAME;
    }
    if (flags.testAny(CapabilityFlags{CapabilityFlag::Date, CapabilityFlag::Time})) {
        hints |= SMARTKEY_FIELD_HINT_DATE_OR_TIME;
    }
    return smartkey_engine_classify_field_and_app(
        engine_, hints, ic->program().c_str(), nullptr);
}

void SmartKeyAndroidEngine::syncSessionContext(InputContext *ic, SmartKeyAndroidState *state,
                                                 const std::string &langCode) {
    if (ic == nullptr || state == nullptr || state->session() == nullptr) {
        return;
    }
    state->setEngineCell(engineCell_);
    const std::string effectiveLang = langCode.empty() ? std::string("en") : langCode;
    if (state->lastLang != effectiveLang) {
        smartkey_session_set_lang(state->session(), effectiveLang.c_str());
        state->lastLang = effectiveLang;
    }
    if (state->lastApp != ic->program()) {
        smartkey_session_set_app(state->session(), ic->program().c_str());
        state->lastApp = ic->program();
    }
    const uint8_t profile = classifyContextProfile(ic);
    if (state->lastProfile != profile) {
        smartkey_session_set_profile(state->session(), profile);
        state->lastProfile = profile;
    }
    smartkey_session_set_mobile_options(
        state->session(),
        *config_.autoCapitalizeSentence ? 1 : 0,
        *config_.doubleSpacePeriod);
    const auto it = composers_.find(effectiveLang);
    const bool usesComp = it != composers_.end() && it->second->usesPreeditComposition();
    const bool canUsePreedit = ic->capabilityFlags().test(CapabilityFlag::Preedit);
    smartkey_session_set_mobile_vi_composing(state->session(), usesComp && canUsePreedit);
}

void SmartKeyAndroidEngine::clearPreeditUI(InputContext *ic, SmartKeyAndroidState *state) {
    if (state != nullptr) {
        state->activePreedit.clear();
    }
    if (ic != nullptr) {
        ic->inputPanel().reset();
        ic->updatePreedit();
        ic->updateUserInterface(UserInterfaceComponent::InputPanel);
    }
}

void SmartKeyAndroidEngine::commitPendingPreedit(InputContext *ic, SmartKeyAndroidState *state) {
    if (ic == nullptr || state == nullptr || state->activePreedit.empty()) {
        return;
    }
    std::string text = readSessionFlush(state->session(), engine_);
    if (text.empty()) {
        text = state->activePreedit;
    }
    state->activePreedit.clear();
    ic->commitString(text);
    if (state->session() != nullptr && engine_ != nullptr) {
        SmartKeyAction unused{};
        smartkey_session_process_key(
            state->session(), engine_, SMARTKEY_KEY_FOCUS_LOST, 0, monotonicNowMs(), &unused);
    }
    ic->inputPanel().reset();
    ic->updatePreedit();
    ic->updateUserInterface(UserInterfaceComponent::InputPanel);
}

void SmartKeyAndroidEngine::updatePreeditAndCandidates(InputContext *ic,
                                                       SmartKeyAndroidState *state) {
    if (ic == nullptr || state == nullptr) {
        return;
    }
    if (state->activePreedit.empty()) {
        clearPreeditUI(ic, state);
        return;
    }

    ic->inputPanel().reset();

    if (ic->capabilityFlags().test(CapabilityFlag::Preedit)) {
        Text clientPreedit(state->activePreedit, TextFormatFlag::Underline);
        clientPreedit.setCursor(static_cast<int>(state->activePreedit.size()));
        ic->inputPanel().setClientPreedit(clientPreedit);
    }

    if (*config_.enableCandidateBar && engine_ != nullptr && state->session() != nullptr) {
        auto candList = std::make_unique<CommonCandidateList>();
        candList->append<SmartKeyCandidateWord>(
            this, Text(state->activePreedit), state->activePreedit);
        std::vector<std::string> seen;
        seen.push_back(state->activePreedit);

        const size_t maxChips = static_cast<size_t>(std::max(1, *config_.pageSize));
        const uint32_t maxExtra = static_cast<uint32_t>(std::max(0, *config_.pageSize - 1));
        if (maxExtra > 0) {
            const uint32_t requestCount = maxExtra + 1;
            std::vector<const char *> ptrs(requestCount, nullptr);
            std::vector<uint32_t> lens(requestCount, 0);
            const uint32_t count = smartkey_session_suggest_candidates(
                state->session(), engine_, requestCount, ptrs.data(), lens.data());
            for (uint32_t i = 0; i < count && seen.size() < maxChips; ++i) {
                if (ptrs[i] != nullptr && lens[i] > 0) {
                    std::string cand(ptrs[i], lens[i]);
                    if (std::find(seen.begin(), seen.end(), cand) != seen.end()) {
                        continue;
                    }
                    seen.push_back(cand);
                    candList->append<SmartKeyCandidateWord>(this, Text(cand), std::move(cand));
                }
            }
        }
        candList->setPageSize(*config_.pageSize);
        candList->setCursorIncludeUnselected(true);
        ic->inputPanel().setCandidateList(std::move(candList));
    }

    ic->updatePreedit();
    ic->updateUserInterface(UserInterfaceComponent::InputPanel);
}

void SmartKeyAndroidEngine::onCandidateSelected(InputContext *ic, const std::string &word) {
    if (ic == nullptr || engine_ == nullptr || !factory_.registered()) {
        return;
    }
    auto *state = ic->propertyFor(&factory_);
    if (state == nullptr || state->session() == nullptr) {
        return;
    }
    if (!*config_.enabled || state->lastProfile == SMARTKEY_PROFILE_BYPASS) {
        return;
    }

    const std::string prevPreedit = state->activePreedit;
    const bool hadPreedit = !prevPreedit.empty();
    const uint32_t preeditChars = utf8CharCount(prevPreedit);
    const uint64_t nowMs = monotonicNowMs();
    SmartKeyAction action{};
    std::string commitText;
    if (smartkey_session_select_candidate(
            state->session(), engine_, word.c_str(), true, nowMs, &action) &&
        action.kind == SMARTKEY_ACTION_REPLACE &&
        action.insert_utf8 != nullptr &&
        action.insert_byte_len > 0) {
        commitText.assign(action.insert_utf8, action.insert_byte_len);
    } else {
        commitText = word + " ";
        SmartKeyAction unused{};
        smartkey_session_process_key(
            state->session(), engine_, SMARTKEY_KEY_NAV_OR_CLICK, 0, nowMs, &unused);
    }

    state->activePreedit.clear();
    const bool hasSurroundingCap =
        ic->capabilityFlags().test(CapabilityFlag::SurroundingText);
    if (!hadPreedit && action.delete_chars > 0) {
        if (!hasSurroundingCap) {
            ic->inputPanel().reset();
            ic->updatePreedit();
            ic->updateUserInterface(UserInterfaceComponent::InputPanel);
            return;
        }
        deleteSurroundingScalarChars(ic, action.delete_chars);
    } else if (hadPreedit && action.delete_chars > preeditChars) {
        if (!hasSurroundingCap) {
            ic->inputPanel().reset();
            ic->updatePreedit();
            ic->updateUserInterface(UserInterfaceComponent::InputPanel);
            return;
        }
        const uint32_t extraDelete = action.delete_chars - preeditChars;
        ic->inputPanel().reset();
        ic->updatePreedit();
        deleteSurroundingScalarChars(ic, extraDelete, prevPreedit);
    }
    ic->commitString(commitText);
    ic->inputPanel().reset();
    ic->updatePreedit();
    ic->updateUserInterface(UserInterfaceComponent::InputPanel);
}

void SmartKeyAndroidEngine::keyEvent(const InputMethodEntry &entry, KeyEvent &event) {
    if (event.isRelease() || event.key().isModifier()) {
        return;
    }
    auto *ic = event.inputContext();
    if (ic == nullptr || engine_ == nullptr || !factory_.registered()) {
        return;
    }
    auto *state = ic->propertyFor(&factory_);
    if (state == nullptr || state->session() == nullptr) {
        return;
    }

    syncSessionContext(ic, state, entry.languageCode());

    if (!*config_.enabled || state->lastProfile == SMARTKEY_PROFILE_BYPASS) {
        commitPendingPreedit(ic, state);
        return;
    }

    bool isShortcutReset = false;
    uint8_t keyKind = SMARTKEY_KEY_CHAR;
    uint32_t cp = 0;
    const uint64_t nowMs = monotonicNowMs();

    if (!decodeKeyEvent(event, isShortcutReset, keyKind, cp) || isShortcutReset) {
        commitPendingPreedit(ic, state);
        SmartKeyAction unused{};
        smartkey_session_process_key(
            state->session(), engine_, SMARTKEY_KEY_NAV_OR_CLICK, 0, nowMs, &unused);
        return;
    }

    const bool canUsePreedit = ic->capabilityFlags().test(CapabilityFlag::Preedit);

    // Case A: Word is currently held in inline composing span
    if (!state->activePreedit.empty()) {
        if (keyKind == SMARTKEY_KEY_BACKSPACE) {
            SmartKeyAction unused{};
            smartkey_session_process_key(
                state->session(), engine_, SMARTKEY_KEY_BACKSPACE, 0, nowMs, &unused);
            state->activePreedit = readSessionPreedit(state->session(), engine_);
            event.filterAndAccept();
            updatePreeditAndCandidates(ic, state);
            return;
        }

        if (keyKind != SMARTKEY_KEY_CHAR) {
            std::string flushText = readSessionFlush(state->session(), engine_);
            if (flushText.empty()) {
                flushText = state->activePreedit;
            }
            SmartKeyAction unused{};
            smartkey_session_process_key(
                state->session(), engine_, keyKind, cp, nowMs, &unused);
            state->activePreedit.clear();
            ic->commitString(flushText);
            ic->inputPanel().reset();
            ic->updatePreedit();
            ic->updateUserInterface(UserInterfaceComponent::InputPanel);
            return;
        }

        const std::string prevPreedit = state->activePreedit;
        const bool hadPreedit = !prevPreedit.empty();
        SmartKeyHostCaps hostCaps{};
        hostCaps.supports_preedit =
            ic->capabilityFlags().test(CapabilityFlag::Preedit);
        hostCaps.supports_surrounding_text =
            ic->capabilityFlags().test(CapabilityFlag::SurroundingText);

        std::string preCursorUtf8;
        bool hasSurrounding = false;
        if (hostCaps.supports_surrounding_text && ic->surroundingText().isValid()) {
            const auto &sur = ic->surroundingText();
            const std::string &full = sur.text();
            const uint32_t cur = sur.cursor();
            if (cur <= utf8CharCount(full)) {
                preCursorUtf8 = utf8PrefixChars(full, cur);
                hasSurrounding = true;
            }
        }

        SmartKeyTurnResult turn = smartkey_session_step_turn(
            state->session(),
            engine_,
            keyKind,
            cp,
            nowMs,
            hostCaps,
            hasSurrounding ? preCursorUtf8.c_str() : nullptr,
            prevPreedit.empty() ? nullptr : prevPreedit.c_str());

        switch (turn.kind) {
        case SMARTKEY_TURN_UPDATE_PREEDIT: {
            std::string nextPreedit =
                turn.text != nullptr ? std::string(turn.text) : std::string{};
            smartkey_turn_result_free(turn);
            state->activePreedit = std::move(nextPreedit);
            event.filterAndAccept();
            updatePreeditAndCandidates(ic, state);
            return;
        }
        case SMARTKEY_TURN_CLEAR_PREEDIT_AND_COMMIT: {
            const std::string committed =
                turn.text != nullptr ? std::string(turn.text) : std::string{};
            const bool forwardTrigger = turn.forward_trigger;
            smartkey_turn_result_free(turn);
            state->activePreedit.clear();
            ic->inputPanel().setClientPreedit(Text());
            ic->inputPanel().reset();
            ic->updatePreedit();
            ic->updateUserInterface(UserInterfaceComponent::InputPanel);
            if (!committed.empty()) {
                ic->commitString(committed);
            }
            if (!forwardTrigger) {
                event.filterAndAccept();
            }
            return;
        }
        case SMARTKEY_TURN_REPLACE_COMMITTED: {
            const std::string replacement =
                turn.text != nullptr ? std::string(turn.text) : std::string{};
            const uint32_t del = turn.delete_chars;
            const bool forwardTrigger = turn.forward_trigger;
            smartkey_turn_result_free(turn);
            state->activePreedit.clear();
            if (hadPreedit || del == 0) {
                ic->inputPanel().setClientPreedit(Text());
                ic->inputPanel().reset();
                ic->updatePreedit();
            }
            if (del > 0 && hostCaps.supports_surrounding_text) {
                deleteSurroundingScalarChars(ic, del, prevPreedit);
            }
            if (!replacement.empty()) {
                ic->commitString(replacement);
            }
            ic->inputPanel().reset();
            ic->updatePreedit();
            ic->updateUserInterface(UserInterfaceComponent::InputPanel);
            if (!forwardTrigger) {
                event.filterAndAccept();
            }
            return;
        }
        case SMARTKEY_TURN_CONSUME_NOOP: {
            smartkey_turn_result_free(turn);
            event.filterAndAccept();
            return;
        }
        case SMARTKEY_TURN_FORWARD_KEY:
        default: {
            smartkey_turn_result_free(turn);
            return;
        }
        }
    }

    // Case B: Idle / post-commit state (or TYPE_NULL field without Preedit capability)
    SmartKeyAction action{};
    if (!smartkey_session_process_key(
            state->session(), engine_, keyKind, cp, nowMs, &action)) {
        return;
    }

    if (action.kind == SMARTKEY_ACTION_REPLACE) {
        event.filterAndAccept();
        if (action.delete_chars > 0) {
            deleteSurroundingScalarChars(ic, action.delete_chars);
        }
        if (action.insert_utf8 != nullptr && action.insert_byte_len > 0) {
            ic->commitString(std::string(action.insert_utf8, action.insert_byte_len));
        }
        return;
    }

    if (canUsePreedit && keyKind == SMARTKEY_KEY_CHAR && cp != '`') {
        std::string nextPreedit = readSessionPreedit(state->session(), engine_);
        if (!nextPreedit.empty()) {
            state->activePreedit = std::move(nextPreedit);
            event.filterAndAccept();
            updatePreeditAndCandidates(ic, state);
        }
    }
}

void SmartKeyAndroidEngine::activate(const InputMethodEntry &entry, InputContextEvent &event) {
    auto *ic = event.inputContext();
    if (ic == nullptr || !factory_.registered()) {
        return;
    }
    if (auto *state = ic->propertyFor(&factory_)) {
        syncSessionContext(ic, state, entry.languageCode());
    }
}

void SmartKeyAndroidEngine::deactivate(const InputMethodEntry &entry, InputContextEvent &event) {
    auto *ic = event.inputContext();
    if (ic != nullptr && factory_.registered()) {
        if (auto *state = ic->propertyFor(&factory_)) {
            if (event.type() == EventType::InputContextSwitchInputMethod && ic->hasFocus()) {
                commitPendingPreedit(ic, state);
            }
        }
    }
    reset(entry, event);
    if (engine_ != nullptr) {
        smartkey_engine_flush_now(engine_);
    }
}

void SmartKeyAndroidEngine::reset(const InputMethodEntry &entry, InputContextEvent &event) {
    FCITX_UNUSED(entry);
    auto *ic = event.inputContext();
    if (ic == nullptr || !factory_.registered()) {
        return;
    }
    const bool isImSwitch =
        (event.type() == EventType::InputContextSwitchInputMethod);
    if (auto *state = ic->propertyFor(&factory_)) {
        state->activePreedit.clear();
        if (state->session() != nullptr && engine_ != nullptr) {
            if (isImSwitch) {
                smartkey_session_reset_for_lang_switch(state->session(), engine_);
            } else {
                smartkey_session_reset(state->session(), engine_);
            }
        }
    }
    ic->inputPanel().reset();
    ic->updatePreedit();
    ic->updateUserInterface(UserInterfaceComponent::InputPanel);
    if (event.type() == EventType::InputContextFocusOut && engine_ != nullptr) {
        smartkey_engine_flush_now(engine_);
    }
}

} // namespace fcitx::smartkey

FCITX_ADDON_FACTORY_V2(smartkey, fcitx::smartkey::SmartKeyAndroidEngineFactory)
