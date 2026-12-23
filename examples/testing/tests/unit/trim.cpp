#include "check.hpp"
#include "textkit.hpp"

int main() {
    EXPECT(textkit::trim("  hi  ") == "hi");
    EXPECT(textkit::trim("\tone two\n") == "one two");
    EXPECT(textkit::trim("\vhi\f") == "hi");
    EXPECT(textkit::trim("   ").empty());
    return 0;
}
