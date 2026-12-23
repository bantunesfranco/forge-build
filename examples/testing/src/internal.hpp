#pragma once

// Private to the library: not in an include.public directory, so only the
// library's own sources and its scoped tests can include it.
namespace textkit::internal {

bool is_blank(char c);

}  // namespace textkit::internal
