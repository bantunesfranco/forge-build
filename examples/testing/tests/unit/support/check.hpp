#pragma once

// A minimal check: no test framework is needed to use `forge test`. A test
// program passes when it exits with 0, and fails on any other exit code.
void expect(bool condition, const char* what, const char* file, int line);

#define EXPECT(condition) expect((condition), #condition, __FILE__, __LINE__)
