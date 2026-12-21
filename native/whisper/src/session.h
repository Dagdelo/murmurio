// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The sidecar's protocol logic, apart from the process plumbing in main.cpp so the tests can drive it.
#pragma once

#include "decoder.h"
#include "frames.h"
#include "vad.h"

#include <atomic>
#include <condition_variable>
#include <deque>
#include <functional>
#include <mutex>
#include <string>
#include <thread>

namespace stt {

constexpr int kSources = 9;
constexpr uint8_t kProtocolVersion = 2;
// READY feature bits: bit 0 the CPU runs AVX2, bit 2 the model decodes on the GPU, bit 3 on CUDA and
// bit 4 on Vulkan (each with bit 2). Bit 1 is unused.
constexpr uint32_t kDecoderGpu = 1u << 2;
constexpr uint32_t kDecoderCuda = 1u << 3;
constexpr uint32_t kDecoderVulkan = 1u << 4;

struct LoadRequest {
	uint64_t worker = 0;
	int threads = 0;
	std::string language;
	Device device = Device::Cpu;
	int beam_size = 1;
};

// Pure: reads and checks a LOAD payload.
bool parse_load(Reader& r, LoadRequest& out);

class Session {
public:
	using Send = std::function<void(uint8_t type, const std::vector<uint8_t>& payload)>;

	Session(std::string model_path, std::string vad_path, std::string whisper_commit, bool has_avx2, Send send);
	Session(const Session&) = delete;
	Session& operator=(const Session&) = delete;
	~Session();

	void handle(const Frame& frame);
	// Stops the worker: aborts the running decode and drops the queue.
	void shutdown();

private:
	struct Job {
		uint8_t source;
		uint64_t generation;
		uint64_t req_id;
		uint64_t utterance;
		uint64_t base;
		std::string language;
		bool final;
		std::string prompt;
		std::vector<float> pcm;
	};

	// `req_id` is 0 when the error is not about one decode request (host ids start at 1).
	void error(const char* code, uint64_t req_id = 0);
	void on_load(Reader& r);
	void on_open(Reader& r);
	void on_vad(Reader& r);
	void on_decode(Reader& r);
	void on_reset(Reader& r);
	void on_cancel(Reader& r);
	void run_worker();
	static Writer identity(const Job& job);
	void cancelled(const Job& job);

	std::string model_path_;
	std::string vad_path_;
	std::string whisper_commit_;
	bool has_avx2_;
	Send send_;

	bool loaded_ = false;
	Decoder decoder_;
	struct Slot {
		VadStream vad;
		uint64_t generation = 0;
		uint64_t sequence = 0;
		uint64_t next = 0;
		bool active = false;
		bool eof = false;
	};
	Slot slots_[kSources];
	uint64_t last_request_ = 0;

	std::mutex mutex_;
	std::condition_variable wake_;
	std::deque<Job> queue_;
	bool stopping_ = false;
	const Job* running_ = nullptr;
	std::atomic<bool> abort_{false};
	std::thread worker_;
};

}  // namespace stt
