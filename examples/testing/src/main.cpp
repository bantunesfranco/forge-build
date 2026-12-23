#include <iostream>

#include "textkit.hpp"

int main() {
    const std::string line = "  forge runs the tests  ";
    std::cout << "trimmed: '" << textkit::trim(line) << "'\n";
    std::cout << "words: " << textkit::count_words(line) << "\n";
    return 0;
}
