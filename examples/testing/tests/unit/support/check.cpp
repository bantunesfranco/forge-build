#include "check.hpp"

#include <cstdio>
#include <cstdlib>

void expect(bool condition, const char* what, const char* file, int line) {
    if (!condition) {
        std::fprintf(stderr, "%s:%d: check failed: %s\n", file, line, what);
        std::exit(1);
    }
}
