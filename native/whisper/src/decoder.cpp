// SPDX-License-Identifier: AGPL-3.0-or-later

#include "decoder.h"

#include "ggml-backend.h"
#include "whisper.h"

#include <algorithm>

extern "C" WHISPER_API ggml_backend_dev_t murmurio_encoder_device(whisper_context* ctx);

namespace stt {

namespace {

// One encoder position covers two mel frames. Round up with 1.28 s of padding to avoid processing
// the full 30 seconds on the CPU for each short phrase.
constexpr int cpu_audio_context(size_t samples, int model_limit) {
	constexpr int stride = WHISPER_HOP_LENGTH * 2;
	constexpr int block = 64;
	const int frames = static_cast<int>((samples + stride - 1) / stride);
	return std::min(model_limit, std::max(2 * block, ((frames + block - 1) / block + 1) * block));
}

static_assert(cpu_audio_context(WHISPER_SAMPLE_RATE, 1500) == 128);
static_assert(cpu_audio_context(WHISPER_SAMPLE_RATE * 15, 1500) == 832);
static_assert(cpu_audio_context(WHISPER_SAMPLE_RATE * 30, 1500) == 1500);

bool aborted(void* user) {
	return static_cast<const std::atomic<bool>*>(user)->load();
}

uint32_t centis_to_ms(int64_t cs) {
	return static_cast<uint32_t>(std::max<int64_t>(cs, 0) * 10);
}

bool has_valid_end(const Piece& piece) {
	return piece.t1_cs >= 0 && piece.t1_cs >= piece.t0_cs;
}

}  // namespace

std::vector<Word> group_words(const std::vector<Piece>& pieces) {
	std::vector<Word> words;
	int count = 0;
	float sum = 0.0f;
	for (const Piece& piece : pieces) {
		if (piece.text.empty()) continue;
		if (piece.text[0] == ' ' || words.empty()) {
			if (!words.empty()) words.back().p = sum / static_cast<float>(count);
			const uint32_t start_ms = centis_to_ms(piece.t0_cs);
			words.push_back({piece.text, start_ms, has_valid_end(piece) ? centis_to_ms(piece.t1_cs) : start_ms, piece.p});
			count = 1;
			sum = piece.p;
		} else {
			Word& word = words.back();
			word.text += piece.text;
			// An inverted or missing end keeps the latest valid end instead of moving the word backwards.
			if (has_valid_end(piece)) word.end_ms = std::max(word.end_ms, centis_to_ms(piece.t1_cs));
			count++;
			sum += piece.p;
		}
	}
	if (!words.empty()) words.back().p = sum / static_cast<float>(count);
	for (Word& word : words) {
		const size_t first = word.text.find_first_not_of(' ');
		word.text = first == std::string::npos ? std::string() : word.text.substr(first);
	}
	words.erase(std::remove_if(words.begin(), words.end(), [](const Word& w) { return w.text.empty(); }), words.end());
	return words;
}

Decoder::~Decoder() {
	if (ctx_ != nullptr) whisper_free(ctx_);
}

int next_gpu(int from, std::string* backend) {
	int index = 0;
	for (size_t i = 0; i < ggml_backend_dev_count(); i++) {
		ggml_backend_dev_t dev = ggml_backend_dev_get(i);
		const enum ggml_backend_dev_type type = ggml_backend_dev_type(dev);
		if (type != GGML_BACKEND_DEVICE_TYPE_GPU && type != GGML_BACKEND_DEVICE_TYPE_IGPU) continue;
		// The n-th GPU here is whisper.cpp's gpu_device n. ggml lists CUDA before Vulkan, so this is CUDA, Vulkan, CPU.
		if (index++ < from) continue;
		ggml_backend_t backend_handle = ggml_backend_dev_init(dev, nullptr);
		if (backend_handle == nullptr) continue;
		ggml_backend_free(backend_handle);
		if (backend != nullptr) {
			const char* name = ggml_backend_reg_name(ggml_backend_dev_backend_reg(dev));
			*backend = name != nullptr ? name : "";
		}
		return index - 1;
	}
	return -1;
}

bool gpu_starts() { return next_gpu(0) >= 0; }

LoadStatus Decoder::load(const std::string& model_path, const std::string& language, int threads, Device device,
                         int beam_size) {
	// A partial LOAD (e.g. invalid Silero) needs a fresh process.
	if (ctx_) return LoadStatus::ModelFailed;
	std::string backend;
	int gpu = device != Device::Cpu ? next_gpu(0, &backend) : -1;
	if (device == Device::Cuda && backend != "CUDA") return LoadStatus::GpuUnavailable;
	if (device == Device::Gpu && gpu < 0) return LoadStatus::GpuUnavailable;
	whisper_context_params params = whisper_context_default_params();
	params.use_gpu = false;
	// A GPU that starts but cannot hold the model (memory, driver) hands over to the next GPU, then to the CPU.
	// An explicit Gpu request never lands on the CPU.
	while (gpu >= 0) {
		params.use_gpu = true;
		params.gpu_device = gpu;
		ctx_ = whisper_init_from_file_with_params(model_path.c_str(), params);
		if (ctx_ != nullptr) break;
		if (device == Device::Cuda) return LoadStatus::GpuUnavailable;
		gpu = next_gpu(gpu + 1, &backend);
	}
	if (ctx_ == nullptr && (device == Device::Auto || device == Device::Cpu)) {
		params.use_gpu = false;
		backend.clear();
		ctx_ = whisper_init_from_file_with_params(model_path.c_str(), params);
	}
	if (ctx_ == nullptr) return LoadStatus::ModelFailed;
	threads_ = threads;
	beam_size_ = beam_size;
	on_gpu_ = params.use_gpu;
	// A successful probe does not prove that Whisper used that adapter.
	const std::atomic<bool> abort{false};
	if (!decode(std::vector<float>(16000), "", abort, false, language).ok) return LoadStatus::ModelFailed;
	const auto dev = murmurio_encoder_device(ctx_);
	if (!dev) return LoadStatus::ModelFailed;
	adapter_ = ggml_backend_dev_description(dev);
	backend_ = ggml_backend_reg_name(ggml_backend_dev_backend_reg(dev));
	if (adapter_.empty() || adapter_.size() > 255 || backend_ != (on_gpu_ ? backend : "CPU")) {
		return LoadStatus::GpuUnavailable;
	}
	return LoadStatus::Ok;
}

DecodeResult Decoder::decode(const std::vector<float>& pcm, const std::string& prompt, const std::atomic<bool>& abort,
                             bool final, const std::string& language) {
	DecodeResult result;
	if (ctx_ == nullptr) return result;
	// Interims stay greedy so they keep up with speech; beam search only spends its extra time on finals.
	const bool beam = final && beam_size_ > 1;
	whisper_full_params params =
	    whisper_full_default_params(beam ? WHISPER_SAMPLING_BEAM_SEARCH : WHISPER_SAMPLING_GREEDY);
	if (beam) params.beam_search.beam_size = beam_size_;
	if (!on_gpu_) params.audio_ctx = cpu_audio_context(pcm.size(), whisper_n_audio_ctx(ctx_));
	params.n_threads = threads_;
	params.language = language.c_str();
	params.translate = false;
	params.no_context = true;
	params.single_segment = false;
	params.print_progress = false;
	params.print_realtime = false;
	params.print_timestamps = false;
	params.print_special = false;
	params.token_timestamps = true;
	params.suppress_blank = true;
	params.temperature_inc = 0.0f;
	params.initial_prompt = prompt.empty() ? nullptr : prompt.c_str();
	params.abort_callback = aborted;
	params.abort_callback_user_data = const_cast<std::atomic<bool>*>(&abort);

	const int status = whisper_full(ctx_, params, pcm.data(), static_cast<int>(pcm.size()));
	if (abort.load()) {
		result.cancelled = true;
		return result;
	}
	if (status != 0) return result;

	std::vector<Piece> pieces;
	const whisper_token eot = whisper_token_eot(ctx_);
	const int segments = whisper_full_n_segments(ctx_);
	for (int s = 0; s < segments; s++) {
		result.no_speech_prob = std::max(result.no_speech_prob, whisper_full_get_segment_no_speech_prob(ctx_, s));
		const int tokens = whisper_full_n_tokens(ctx_, s);
		for (int t = 0; t < tokens; t++) {
			const whisper_token_data data = whisper_full_get_token_data(ctx_, s, t);
			if (data.id >= eot) continue;
			pieces.push_back({whisper_full_get_token_text(ctx_, s, t), data.t0, data.t1, data.p});
		}
	}
	result.words = group_words(pieces);
	for (const Word& word : result.words) {
		if (!result.text.empty()) result.text += ' ';
		result.text += word.text;
	}
	result.ok = true;
	return result;
}

}  // namespace stt
