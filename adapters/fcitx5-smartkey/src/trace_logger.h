/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

#ifndef FCITX5_SMARTKEY_TRACE_LOGGER_H
#define FCITX5_SMARTKEY_TRACE_LOGGER_H

#include <cerrno>
#include <cstdint>
#include <cstdio>
#include <fcntl.h>
#include <filesystem>
#include <string>
#include <string_view>
#include <sys/stat.h>
#include <unistd.h>
#include <utility>

#include "smartkey.h"
#include "smartkey_utf8.h"

namespace fcitx::smartkey {

using ::smartkey::common::appendJsonEscaped;
using ::smartkey::common::appendJsonString;
using ::smartkey::common::countUtf8Chars;
using ::smartkey::common::decodeUtf8Codepoint;
using ::smartkey::common::encodeUtf8;
using ::smartkey::common::extractSurroundingSlice;
using ::smartkey::common::hasPrecedingWordChar;
using ::smartkey::common::isUnicodeWordCodepoint;
using ::smartkey::common::stepUtf8Codepoint;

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
    } else if (mode == "EditingRestored" || mode == "EditingPrevious") {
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

inline bool ensureOwnerDir0700(const std::filesystem::path &dir) {
    if (dir.empty()) {
        return false;
    }
    std::string clean = dir.string();
    while (clean.size() > 1 && clean.back() == '/') {
        clean.pop_back();
    }
    if (clean.empty()) {
        return false;
    }
    const std::filesystem::path normDir(clean);
    std::error_code ec;
    std::filesystem::create_directories(normDir, ec);
    int openFlags = O_RDONLY | O_DIRECTORY | O_CLOEXEC;
#ifdef O_NOFOLLOW
    openFlags |= O_NOFOLLOW;
#endif
    int fd = -1;
    do {
        fd = ::open(normDir.c_str(), openFlags);
    } while (fd < 0 && errno == EINTR);
    if (fd < 0) {
        return false;
    }
    struct ScopedFd {
        int fd;
        ~ScopedFd() {
            if (fd >= 0) {
                ::close(fd);
            }
        }
    } guard{fd};

    struct stat st{};
    if (::fstat(fd, &st) != 0 || !S_ISDIR(st.st_mode) ||
        st.st_uid != ::geteuid()) {
        return false;
    }
    return ((st.st_mode & 0777) == 0700) || (::fchmod(fd, 0700) == 0);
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

    void rotateActiveFile(int64_t utcDay) {
        closeIfOpen();
        const auto activePath = pathForDay(utcDay, false);
        const auto rotatedPath = pathForDay(utcDay, true);
        const uid_t selfUid = ::geteuid();
        struct stat activeSt{};
        if (::lstat(activePath.c_str(), &activeSt) != 0 ||
            S_ISLNK(activeSt.st_mode) || !S_ISREG(activeSt.st_mode) ||
            activeSt.st_uid != selfUid) {
            rotationFailed_ = true;
            return;
        }
        struct stat rotSt{};
        if (::lstat(rotatedPath.c_str(), &rotSt) == 0) {
            if (S_ISLNK(rotSt.st_mode) || !S_ISREG(rotSt.st_mode) ||
                rotSt.st_uid != selfUid) {
                rotationFailed_ = true;
                return;
            }
        } else if (errno != ENOENT) {
            rotationFailed_ = true;
            return;
        }
        std::error_code ec;
        std::filesystem::rename(activePath, rotatedPath, ec);
        if (ec) {
            rotationFailed_ = true;
            return;
        }
        int openFlags = O_CREAT | O_WRONLY | O_TRUNC | O_APPEND | O_CLOEXEC;
#ifdef O_NOFOLLOW
        openFlags |= O_NOFOLLOW;
#endif
        fd_ = ::open(activePath.c_str(), openFlags, 0600);
        if (fd_ < 0) {
            rotationFailed_ = true;
            return;
        }
        struct stat st{};
        if (::fstat(fd_, &st) != 0 || !S_ISREG(st.st_mode) ||
            st.st_uid != selfUid) {
            closeIfOpen();
            rotationFailed_ = true;
            return;
        }
        (void)::fchmod(fd_, 0600);
        openUtcDay_ = utcDay;
        bytesWritten_ = 0;
    }

    void ensureOpen(uint64_t epochMs) {
        if (logDir_.empty() || rotationFailed_) {
            return;
        }
        const int64_t utcDay = static_cast<int64_t>(epochMs / 86400000ULL);
        if (fd_ >= 0 && openUtcDay_ != utcDay) {
            closeIfOpen();
        }
        if (fd_ >= 0 && bytesWritten_ >= maxFileBytes_) {
            rotateActiveFile(utcDay);
        }
        if (fd_ >= 0 || rotationFailed_) {
            return;
        }

        if (!ensureOwnerDir0700(logDir_)) {
            return;
        }
        const auto activePath = pathForDay(utcDay, false);
        int openFlags = O_CREAT | O_WRONLY | O_APPEND | O_CLOEXEC;
#ifdef O_NOFOLLOW
        openFlags |= O_NOFOLLOW;
#endif
        fd_ = ::open(activePath.c_str(), openFlags, 0600);
        if (fd_ < 0) {
            return;
        }
        struct stat st{};
        if (::fstat(fd_, &st) != 0 || !S_ISREG(st.st_mode) ||
            st.st_uid != ::geteuid()) {
            closeIfOpen();
            return;
        }
        (void)::fchmod(fd_, 0600);
        if (st.st_size > 0) {
            bytesWritten_ = static_cast<uint64_t>(st.st_size);
        } else {
            bytesWritten_ = 0;
        }
        openUtcDay_ = utcDay;
        if (bytesWritten_ >= maxFileBytes_) {
            rotateActiveFile(utcDay);
        }
    }

    bool rotationFailed_ = false;

    std::filesystem::path logDir_;
    int fd_ = -1;
    int64_t openUtcDay_ = -1;
    uint64_t bytesWritten_ = 0;
    uint64_t maxFileBytes_ = kDefaultMaxFileBytes;
    uint64_t lastMonoMs_ = 0;
    bool hasLastMono_ = false;
    std::string lineBuf_;
};

} // namespace fcitx::smartkey

#endif // FCITX5_SMARTKEY_TRACE_LOGGER_H
