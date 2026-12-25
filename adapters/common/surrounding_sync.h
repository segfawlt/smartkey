// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once

#include "smartkey_utf8.h"

#include <cstddef>
#include <cstdint>
#include <limits>
#include <string>
#include <string_view>

namespace smartkey::common {

inline bool isWaylandFrontend(std::string_view frontend) {
    return frontend == "wayland" || frontend == "wayland_v2";
}

enum class DeleteCheckVerdict : uint8_t {
    NoCheck,
    StalePreCommit,
    Stale = StalePreCommit,
    Confirmed,
    DroppedDeletion,
    Inconclusive,
};

struct SurroundingSyncTracker {
    static constexpr uint32_t kPrefixTailCap = 16;
    static constexpr uint32_t kMaxUnansweredDeletes = 3;
    static constexpr uint32_t kMaxStaleEchoes = 4;

    struct PendingDeleteCheck {
        bool active = false;
        bool atBufferStart = false;
        uint32_t preCursorChars = 0;
        uint32_t deleteChars = 0;
        uint32_t prefixTailChars = 0;
        uint32_t expectedSuccessCursor = 0;
        uint32_t expectedDroppedCursor = 0;
        uint32_t staleEchoes = 0;
        std::string prefixTailUtf8;
        std::string preTailUtf8;
        std::string expectedSuccessSuffix;
        std::string expectedDroppedSuffix;

        void clear() {
            active = false;
            atBufferStart = false;
            preCursorChars = 0;
            deleteChars = 0;
            prefixTailChars = 0;
            expectedSuccessCursor = 0;
            expectedDroppedCursor = 0;
            staleEchoes = 0;
            prefixTailUtf8.clear();
            preTailUtf8.clear();
            expectedSuccessSuffix.clear();
            expectedDroppedSuffix.clear();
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
    }

    bool canUseDeleteSurrounding(bool hasSurroundingCap,
                                 bool isSurroundingValid, uint32_t cursor,
                                 uint32_t deleteChars,
                                 std::string_view frontend) const {
        return !surroundingUntrusted && hasSurroundingCap &&
               isSurroundingValid && cursor >= deleteChars &&
               deleteChars <= static_cast<uint32_t>(std::numeric_limits<int>::max()) &&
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
                        uint32_t deleteChars, std::string_view insertedUtf8) {
        surroundingSynced = false;
        awaitingUpdateSinceDelete = true;
        pendingCheck_.clear();
        if (deleteChars == 0 || insertedUtf8.empty() ||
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
        pendingCheck_.deleteChars = deleteChars;
        pendingCheck_.prefixTailChars = delStartCp - prefixTailStartCp;
        pendingCheck_.prefixTailUtf8 = std::string(preText.substr(
            prefixTailStartByte, delStartByte - prefixTailStartByte));
        const std::string_view deletedUtf8 =
            preText.substr(delStartByte, preCursorByte - delStartByte);
        pendingCheck_.preTailUtf8 = pendingCheck_.prefixTailUtf8;
        pendingCheck_.preTailUtf8.append(deletedUtf8);
        pendingCheck_.expectedSuccessSuffix = pendingCheck_.prefixTailUtf8;
        pendingCheck_.expectedSuccessSuffix.append(insertedUtf8);
        pendingCheck_.expectedDroppedSuffix = pendingCheck_.preTailUtf8;
        pendingCheck_.expectedDroppedSuffix.append(insertedUtf8);

        const uint32_t insertedChars = countUtf8Chars(insertedUtf8);
        pendingCheck_.expectedSuccessCursor = delStartCp + insertedChars;
        pendingCheck_.expectedDroppedCursor = preCursorChars + insertedChars;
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

        if (anchorChars == cursorChars) {
            const bool droppedMatch =
                pendingCheck_.atBufferStart
                    ? (cursorChars == pendingCheck_.expectedDroppedCursor &&
                       before == pendingCheck_.expectedDroppedSuffix)
                    : (before.ends_with(pendingCheck_.expectedDroppedSuffix) &&
                       (cursorChars == pendingCheck_.expectedDroppedCursor ||
                        pendingCheck_.prefixTailChars >= 4));
            if (droppedMatch) {
                pendingCheck_.clear();
                surroundingUntrusted = true;
                surroundingSynced = false;
                awaitingUpdateSinceDelete = false;
                unansweredDeletes = 0;
                return DeleteCheckVerdict::DroppedDeletion;
            }
        }

        const bool confirmedMatch =
            cursorChars == pendingCheck_.expectedSuccessCursor &&
            before.ends_with(pendingCheck_.expectedSuccessSuffix);

        if (!confirmedMatch &&
            cursorChars == pendingCheck_.preCursorChars &&
            before.ends_with(pendingCheck_.preTailUtf8)) {
            ++pendingCheck_.staleEchoes;
            if (pendingCheck_.staleEchoes < kMaxStaleEchoes) {
                return DeleteCheckVerdict::StalePreCommit;
            }
            pendingCheck_.clear();
            return DeleteCheckVerdict::Inconclusive;
        }

        const uint32_t deletedCursor =
            pendingCheck_.preCursorChars - pendingCheck_.deleteChars;
        if (cursorChars == deletedCursor &&
            pendingCheck_.expectedSuccessCursor != cursorChars &&
            before.ends_with(pendingCheck_.prefixTailUtf8)) {
            pendingCheck_.clear();
            awaitingUpdateSinceDelete = false;
            unansweredDeletes = 0;
            return DeleteCheckVerdict::StalePreCommit;
        }

        if (confirmedMatch) {
            pendingCheck_.clear();
            awaitingUpdateSinceDelete = false;
            unansweredDeletes = 0;
            surroundingSynced = true;
            return DeleteCheckVerdict::Confirmed;
        }

        pendingCheck_.clear();
        return DeleteCheckVerdict::Inconclusive;
    }

    void recordPendingDelete(std::string_view preText, uint32_t preCursorChars,
                             uint32_t deleteChars,
                             std::string_view insertedUtf8,
                             bool preSurroundingValid,
                             bool fallbackAvailable = true) {
        if (deleteChars > 0) {
            checkUnansweredBeforeDelete(fallbackAvailable);
        } else {
            awaitingUpdateSinceDelete = false;
        }
        if (!preSurroundingValid || deleteChars == 0) {
            surroundingSynced = false;
            awaitingUpdateSinceDelete = (deleteChars > 0);
            pendingCheck_.clear();
            return;
        }
        armDeleteCheck(preText, preCursorChars, deleteChars, insertedUtf8);
    }

    DeleteCheckVerdict onSurroundingUpdate(std::string_view text,
                                           uint32_t cursorChars,
                                           uint32_t anchorChars) {
        if (!pendingCheck_.active) {
            markSurroundingUpdated();
            return DeleteCheckVerdict::NoCheck;
        }
        return verifyPendingDelete(text, cursorChars, anchorChars);
    }
};

using SurroundingDeleteTracker = SurroundingSyncTracker;

} // namespace smartkey::common
