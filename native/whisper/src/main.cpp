// SPDX-License-Identifier: AGPL-3.0-or-later
#include "frames.h"
#include "platform.h"
#include "session.h"
#include "ggml-backend.h"
#include "whisper.h"

#include <cstdio>
#include <cstdlib>
#include <mutex>
#include <filesystem>

#ifndef TETATET_WHISPER_COMMIT
#define TETATET_WHISPER_COMMIT "unknown"
#endif

namespace {

std::mutex g_write_mutex;

void write_frame(uint8_t type, const std::vector<uint8_t>& payload) {
	std::vector<uint8_t> bytes;
	if (!stt::encode_frame(type, payload, bytes)) return;
	std::lock_guard<std::mutex> lock(g_write_mutex);
	if (std::fwrite(bytes.data(), 1, bytes.size(), stdout) != bytes.size() || std::fflush(stdout) != 0) {
		std::_Exit(4);  // the host went away
	}
}

// whisper.cpp and ggml log model details to stderr; keep errors only. Nothing here ever holds audio or text.
void quiet_log(enum ggml_log_level level, const char* text, void*) {
	if (level == GGML_LOG_LEVEL_ERROR) std::fputs(text, stderr);
}

}  // namespace

#ifdef _WIN32
int wmain(int argc, wchar_t** argv) {
#else
int main(int argc, char** argv) {
#endif
	if (argc != 3) {
		std::fputs("usage: murmurio-stt <model|--vad-only> <vad-model>\n", stderr);
		return 2;
	}
	stt::platform::set_binary_stdio();
	stt::platform::restrict_dll_search();
	stt::platform::lower_priority();
	stt::platform::exit_when_parent_dies();
	whisper_log_set(quiet_log, nullptr);
	// Backends are DLLs beside the executable (GGML_BACKEND_DL): ggml loads the best CPU variant for this machine,
	// and ggml-vulkan when the build has it. Only LOAD's device decides whether Whisper uses a GPU.
	// shortcut: registering ggml-vulkan opens the Vulkan driver even for an explicit CPU load (no GPU memory or work);
	// load it only on a non-CPU LOAD if a driver ever crashes at startup.
	if (std::getenv("GGML_BACKEND_PATH")) return 6;
	const auto exe = stt::platform::executable();
	if (exe.empty()) return 6;
	ggml_backend_load_all_from_path(std::filesystem::u8path(exe).parent_path().u8string().c_str());

	stt::Session session(std::filesystem::path(argv[1]).u8string(), std::filesystem::path(argv[2]).u8string(),
	                      TETATET_WHISPER_COMMIT, stt::platform::cpu_has_avx2(), write_frame);
	stt::FrameParser parser;
	uint8_t buffer[65536];
	while (true) {
		const size_t got = stt::platform::read_stdin(buffer, sizeof buffer);
		if (got == 0) break;  // stdin closed: the host is gone or done
		parser.feed(buffer, got);
		stt::Frame frame;
		while (true) {
			const stt::FrameParser::Status status = parser.next(frame);
			if (status == stt::FrameParser::Status::NeedMore) break;
			if (status == stt::FrameParser::Status::Invalid) {
				stt::Writer w;
				w.str8("bad_frame");
				w.u64(0);
				write_frame(stt::kError, w.bytes);
				session.shutdown();
				return 5;
			}
			session.handle(frame);
		}
	}
	session.shutdown();
	return 0;
}
