// A top-level test: it uses only the public API, and takes its input from the
// `args` of its table in project.toml.
#include <cstdio>
#include <cstring>
#include <string>

#include "textkit.hpp"

int main(int argc, char** argv) {
    if (argc < 3 || std::strcmp(argv[1], "--greeting") != 0) {
        std::fprintf(stderr, "expected the arguments '--greeting <word>' from project.toml\n");
        return 1;
    }

    const std::string text = std::string("  ") + argv[2] + " world  ";
    if (textkit::trim(text) != std::string(argv[2]) + " world") {
        std::fprintf(stderr, "trim gave '%s'\n", textkit::trim(text).c_str());
        return 1;
    }
    if (textkit::count_words(text) != 2) {
        std::fprintf(stderr, "count_words gave %d\n", textkit::count_words(text));
        return 1;
    }
    return 0;
}
