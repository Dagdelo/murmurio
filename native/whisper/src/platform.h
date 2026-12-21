// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The few operating-system calls the sidecar makes. Windows is the shipped target; the POSIX branch exists so the
// protocol and decoding tests can run on a Linux runner.
#pragma once

#include <cstddef>
#include <string>

namespace stt::platform {

std::string executable();
std::string sha256(const std::string& path);

// Binary mode for stdin and stdout, so a 0x0A byte in a frame is not rewritten.
void set_binary_stdio();

// BELOW_NORMAL_PRIORITY_CLASS, so the call, the share and the UI win under contention.
void lower_priority();

// Windows: DLLs load from the executable's own folder and System32 only. No effect elsewhere.
void restrict_dll_search();

// Exits the process when the parent that started it is gone (a second guard besides stdin EOF).
void exit_when_parent_dies();

// Reads what is available on stdin, at most `size` bytes, blocking until there is some. Returns 0 at end of input and
// on error. (fread would wait for a full buffer, which a framed protocol never sends.)
size_t read_stdin(void* buffer, size_t size);

// True when the CPU runs AVX2 code.
bool cpu_has_avx2();

}  // namespace stt::platform
