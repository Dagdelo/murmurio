// SPDX-License-Identifier: AGPL-3.0-or-later

#include "vad.h"

#include "whisper.h"

namespace stt {

std::vector<Span> SpanTracker::push(const float* probs, size_t count, uint64_t window, uint64_t base_sample) {
	std::vector<Span> spans;
	bool open = false;
	uint64_t start = 0;
	for (size_t i = 0; i < count; i++) {
		const uint64_t at = base_sample + static_cast<uint64_t>(i) * window;
		const bool speech = in_speech_ ? probs[i] >= off_ : probs[i] >= on_;
		if (speech && !open) {
			open = true;
			start = at;
		} else if (!speech && open) {
			spans.push_back({start, at});
			open = false;
		}
		in_speech_ = speech;
	}
	if (open) spans.push_back({start, base_sample + static_cast<uint64_t>(count) * window});
	return spans;
}

VadStream::~VadStream() {
	if (ctx_ != nullptr) whisper_vad_free(ctx_);
}

bool VadStream::load(const std::string& path, int threads) {
	whisper_vad_context_params params = whisper_vad_default_context_params();
	params.n_threads = threads;
	params.use_gpu = false;
	ctx_ = whisper_vad_init_from_file_with_params(path.c_str(), params);
	if (ctx_ == nullptr) return false;
	// The streaming API preserves the LSTM buffers, including their initial contents.
	reset();
	return true;
}

bool VadStream::process(const std::vector<float>& pcm, std::vector<Span>& spans, bool eof) {
	spans.clear();
	if (ctx_ == nullptr) return false;
	carry_.insert(carry_.end(), pcm.begin(), pcm.end());
	const size_t real = carry_.size();
	if (eof && real % kWindow) carry_.resize(real + kWindow - real % kWindow, 0);
	const size_t usable = carry_.size() / kWindow * kWindow;
	if (usable == 0) return true;
	if (!whisper_vad_detect_speech_no_reset(ctx_, carry_.data(), static_cast<int>(usable))) return false;
	const int n = whisper_vad_n_probs(ctx_);
	if (n <= 0 || static_cast<size_t>(n) != usable / kWindow) return false;
	spans = tracker_.push(whisper_vad_probs(ctx_), static_cast<size_t>(n), kWindow, position_);
	position_ += eof ? real : usable;
	if (eof && !spans.empty() && spans.back().end > position_) spans.back().end = position_;
	carry_.erase(carry_.begin(), carry_.begin() + static_cast<std::ptrdiff_t>(usable));
	return true;
}

void VadStream::reset(uint64_t base) {
	carry_.clear();
	position_ = base;
	tracker_.reset();
	if (ctx_ != nullptr) whisper_vad_reset_state(ctx_);
}

}  // namespace stt
