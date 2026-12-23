#pragma once

#include <string>

namespace textkit {

// The text without leading and trailing white space.
std::string trim(const std::string& text);

// The number of words separated by white space.
int count_words(const std::string& text);

}  // namespace textkit
