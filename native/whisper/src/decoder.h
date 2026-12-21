// SPDX-License-Identifier: AGPL-3.0-or-later
//
// One whisper.cpp context that decodes one window at a time. It keeps no audio and no text between calls
// (`no_context`); the host sends the window and the prompt with each request.
#pragma once

#include <atomic>
#include <cstdint>
#include <string>
#include <vector>

struct whisper_context;

namespace stt {

struct Word {
	std::string text;
	uint32_t start_ms;
	uint32_t end_ms;
	float p;
};

struct DecodeResult {
	bool ok = false;
	bool cancelled = false;
	std::string text;
	std::vector<Word> words;
	float no_speech_prob = 0.0f;
};

// A token piece with whisper's centisecond times.
struct Piece {
	std::string text;
	int64_t t0_cs;
	int64_t t1_cs;
	float p;
};

// Pure: groups token pieces into words. A piece that starts with a space starts a word.
std::vector<Word> group_words(const std::vector<Piece>& pieces);

// The LOAD request's device byte. Only Whisper's decoder moves; the Silero VAD always runs on the CPU.
enum class Device : uint8_t { Auto = 0, Cpu = 1, Gpu = 2, Cuda = 3 };

enum class LoadStatus { Ok, ModelFailed, GpuUnavailable };

// True when ggml lists a GPU device and a backend starts on it: the device whisper.cpp picks for use_gpu with
// gpu_device 0.
bool gpu_starts();
// The first GPU at or after the `from`-th (whisper.cpp's gpu_device numbering) on which a backend starts, or -1.
// `backend` receives its ggml backend name ("CUDA", "Vulkan"). CUDA is listed before Vulkan.
int next_gpu(int from, std::string* backend = nullptr);

class Decoder {
public:
	Decoder() = default;
	Decoder(const Decoder&) = delete;
	Decoder& operator=(const Decoder&) = delete;
	~Decoder();

	// Auto uses the GPU when one starts and the CPU otherwise. Cpu never touches a GPU. Gpu without a working GPU is
	// GpuUnavailable, never a silent CPU load. `beam_size` 1 is greedy; 3 or 5 is beam search, for finals only.
	LoadStatus load(const std::string& model_path, const std::string& language, int threads, Device device = Device::Cpu,
	                int beam_size = 1);
	// True when the loaded model decodes on the GPU.
	bool on_gpu() const { return on_gpu_; }
	// The ggml backend name of that GPU ("CUDA", "Vulkan"), empty on the CPU.
	const std::string& backend() const { return backend_; }
	// `abort` is polled while decoding; setting it makes decode() return cancelled. Interims are always greedy.
	DecodeResult decode(const std::vector<float>& pcm, const std::string& prompt, const std::atomic<bool>& abort,
	                    bool final, const std::string& language);
	const std::string& adapter() const { return adapter_; }

private:
	whisper_context* ctx_ = nullptr;
	std::string adapter_;
	int threads_ = 2;
	int beam_size_ = 1;
	bool on_gpu_ = false;
	std::string backend_;
};

}  // namespace stt
