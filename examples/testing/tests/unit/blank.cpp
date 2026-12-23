// Reaches what the library keeps to itself: a private header, a private
// define and an internal function that is not part of the public API.
#include "check.hpp"
#include "internal.hpp"

#ifndef TEXTKIT_INTERNAL_CHECKS
#error "a scoped test is compiled with the library's private defines"
#endif

int main() {
    using textkit::internal::is_blank;
    EXPECT(is_blank(' '));
    EXPECT(is_blank('\n'));
    EXPECT(!is_blank('x'));
    return 0;
}
