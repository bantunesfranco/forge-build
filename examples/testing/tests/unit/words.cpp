#include "check.hpp"
#include "textkit.hpp"

int main() {
    EXPECT(textkit::count_words("") == 0);
    EXPECT(textkit::count_words("one") == 1);
    EXPECT(textkit::count_words("  one   two\tthree\n") == 3);
    EXPECT(textkit::count_words("one\ftwo\vthree") == 3);
    return 0;
}
