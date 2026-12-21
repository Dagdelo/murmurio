// SPDX-License-Identifier: AGPL-3.0-or-later

#include "platform.h"

#include <cerrno>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <iomanip>
#include <sstream>
#include <thread>

#if defined(_WIN32)
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <fcntl.h>
#include <io.h>
#include <windows.h>
#include <bcrypt.h>
#include <tlhelp32.h>
#include <intrin.h>
#else
#include <unistd.h>
#include <openssl/evp.h>
#include <chrono>
#endif

namespace stt::platform {

#if defined(_WIN32)

void set_binary_stdio() {
	_setmode(_fileno(stdin), _O_BINARY);
	_setmode(_fileno(stdout), _O_BINARY);
}

void lower_priority() {
	SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
}

void restrict_dll_search() {
	SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
	SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
}

namespace {

DWORD parent_process_id() {
	const HANDLE snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
	if (snapshot == INVALID_HANDLE_VALUE) return 0;
	PROCESSENTRY32W entry;
	entry.dwSize = sizeof entry;
	const DWORD self = GetCurrentProcessId();
	DWORD parent = 0;
	for (BOOL more = Process32FirstW(snapshot, &entry); more; more = Process32NextW(snapshot, &entry)) {
		if (entry.th32ProcessID == self) {
			parent = entry.th32ParentProcessID;
			break;
		}
	}
	CloseHandle(snapshot);
	return parent;
}

}  // namespace

void exit_when_parent_dies() {
	const DWORD parent = parent_process_id();
	if (parent == 0) return;
	const HANDLE handle = OpenProcess(SYNCHRONIZE, FALSE, parent);
	if (handle == nullptr) ExitProcess(3);  // already gone
	std::thread([handle] {
		WaitForSingleObject(handle, INFINITE);
		ExitProcess(3);
	}).detach();
}

size_t read_stdin(void* buffer, size_t size) {
	const int got = _read(0, buffer, static_cast<unsigned int>(size));
	return got > 0 ? static_cast<size_t>(got) : 0;
}

bool cpu_has_avx2() {
	int regs[4];
	__cpuid(regs, 0);
	if (regs[0] < 7) return false;
	__cpuid(regs, 1);
	const bool osxsave = (regs[2] & (1 << 27)) != 0;
	const bool avx = (regs[2] & (1 << 28)) != 0;
	if (!osxsave || !avx) return false;
	if ((_xgetbv(0) & 6) != 6) return false;
	__cpuidex(regs, 7, 0);
	return (regs[1] & (1 << 5)) != 0;
}

#else

void set_binary_stdio() {}
void lower_priority() {}
void restrict_dll_search() {}

void exit_when_parent_dies() {
	const pid_t parent = getppid();
	std::thread([parent] {
		while (true) {
			std::this_thread::sleep_for(std::chrono::milliseconds(250));
			if (getppid() != parent) _exit(3);
		}
	}).detach();
}

size_t read_stdin(void* buffer, size_t size) {
	for (;;) {
		const ssize_t got = ::read(0, buffer, size);
		if (got >= 0) return static_cast<size_t>(got);
		if (errno != EINTR) return 0;
	}
}

bool cpu_has_avx2() {
#if defined(__x86_64__) || defined(__i386__)
	return __builtin_cpu_supports("avx2");
#else
	return false;
#endif
}

#endif

std::string executable() {
#ifdef _WIN32
	std::wstring path(32768, L'\0');
	const auto n = GetModuleFileNameW(nullptr, path.data(), static_cast<DWORD>(path.size()));
	if (!n || n >= path.size()) return {};
	return std::filesystem::path(path.substr(0, n)).u8string();
#else
	std::error_code ec;
	return std::filesystem::read_symlink("/proc/self/exe", ec).string();
#endif
}

std::string sha256(const std::string& path) {
	std::ifstream file(std::filesystem::u8path(path), std::ios::binary);
	if (!file) return {};
	unsigned char buffer[65536], digest[32];
#ifdef _WIN32
	BCRYPT_HASH_HANDLE hash;
	if (BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &hash, nullptr, 0, nullptr, 0, 0)) return {};
	while (file.read(reinterpret_cast<char*>(buffer), sizeof buffer) || file.gcount()) {
		if (BCryptHashData(hash, buffer, static_cast<ULONG>(file.gcount()), 0)) {
			BCryptDestroyHash(hash);
			return {};
		}
	}
	const bool ok = BCryptFinishHash(hash, digest, sizeof digest, 0) == 0;
	BCryptDestroyHash(hash);
#else
	auto* hash = EVP_MD_CTX_new();
	if (!hash) return {};
	bool ok = EVP_DigestInit_ex(hash, EVP_sha256(), nullptr);
	while (ok && (file.read(reinterpret_cast<char*>(buffer), sizeof buffer) || file.gcount())) {
		ok = EVP_DigestUpdate(hash, buffer, file.gcount());
	}
	ok = ok && EVP_DigestFinal_ex(hash, digest, nullptr);
	EVP_MD_CTX_free(hash);
#endif
	if (!ok || !file.eof() || file.bad()) return {};
	std::ostringstream out;
	out << std::hex << std::setfill('0');
	for (const auto byte : digest) out << std::setw(2) << static_cast<unsigned>(byte);
	return out.str();
}

}  // namespace stt::platform
