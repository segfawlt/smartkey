// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <string>
#include <string_view>
#include <vector>

namespace smartkey::common {

inline uint32_t countUtf8Chars(std::string_view text) {
    uint32_t count = 0;
    for (unsigned char b : text) {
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
    if (b >= 0xC2 && b <= 0xDF) {
        len = 2;
    } else if (b >= 0xE0 && b <= 0xEF) {
        len = 3;
    } else if (b >= 0xF0 && b <= 0xF4) {
        len = 4;
    }
    if (len == 1) {
        return idx + 1;
    }
    if (idx + len > text.size()) {
        return idx + 1;
    }
    const unsigned char b1 = static_cast<unsigned char>(text[idx + 1]);
    if (len == 3) {
        if ((b == 0xE0 && b1 < 0xA0) || (b == 0xED && b1 > 0x9F)) {
            return idx + 1;
        }
    } else if (len == 4) {
        if ((b == 0xF0 && b1 < 0x90) || (b == 0xF4 && b1 > 0x8F)) {
            return idx + 1;
        }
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

inline std::string encodeUtf8(uint32_t cp) {
    if (cp > 0x10FFFF || (cp >= 0xD800 && cp <= 0xDFFF)) {
        return {};
    }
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
    } else {
        out.push_back(static_cast<char>(0xF0 | ((cp >> 18) & 0x07)));
        out.push_back(static_cast<char>(0x80 | ((cp >> 12) & 0x3F)));
        out.push_back(static_cast<char>(0x80 | ((cp >> 6) & 0x3F)));
        out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
    }
    return out;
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

inline std::string extractSurroundingSlice(std::string_view text,
                                           uint32_t cursorChars,
                                           uint32_t anchorChars,
                                           uint32_t maxBefore = 24,
                                           uint32_t maxAfter = 8) {
    if (cursorChars > 16384) {
        return "<cursor=" + std::to_string(cursorChars) +
               " bytes=" + std::to_string(text.size()) + ">";
    }

    const uint32_t effMaxBefore = std::min(maxBefore, cursorChars);
    const std::size_t ringCap = static_cast<std::size_t>(effMaxBefore) + 1;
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

    const bool truncatedBefore = cursorChars > effMaxBefore;
    const std::size_t beforeStartByte =
        truncatedBefore ? ring[(cursorChars - effMaxBefore) % ringCap] : 0;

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

} // namespace smartkey::common
