#include "textkit.hpp"

#include "internal.hpp"

namespace textkit::internal {

bool is_blank(char c) {
    return c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\v' || c == '\f';
}

}  // namespace textkit::internal

namespace textkit {

std::string trim(const std::string& text) {
    std::size_t begin = 0;
    std::size_t end = text.size();
    while (begin < end && internal::is_blank(text[begin])) {
        ++begin;
    }
    while (end > begin && internal::is_blank(text[end - 1])) {
        --end;
    }
    return text.substr(begin, end - begin);
}

int count_words(const std::string& text) {
    int words = 0;
    bool in_word = false;
    for (char c : text) {
        if (internal::is_blank(c)) {
            in_word = false;
        } else if (!in_word) {
            in_word = true;
            ++words;
        }
    }
    return words;
}

}  // namespace textkit
