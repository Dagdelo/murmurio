// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Streaming voice activity detection over whisper.cpp's Silero support. The host sends 16 kHz mono chunks of any
// size; this keeps the unfinished window and the LSTM state between chunks and answers with the speech spans in
// the chunk, in absolute samples.
#pragma once

#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

struct whisper_vad_context;

namespace stt {

struct Span {
	uint64_t start;
	uint64_t end;
};

// Window probabilities to speech spans, with hysteresis: speech starts at `on` and ends below `off`. The state
// carries over between calls, so a span that crosses a call is reported as one piece per call.
class SpanTracker {
public:
	SpanTracker(float on = 0.5f, float off = 0.35f) : on_(on), off_(off) {}
	std::vector<Span> push(const float* probs, size_t count, uint64_t window, uint64_t base_sample);
	void reset() { in_speech_ = false; }

private:
	float on_;
	float off_;
	bool in_speech_ = false;
};

class VadStream {
public:
	static constexpr uint64_t kWindow = 512;

	VadStream() = default;
	VadStream(const VadStream&) = delete;
	VadStream& operator=(const VadStream&) = delete;
	~VadStream();

	bool load(const std::string& path, int threads);
	// Returns false when the model failed on this chunk.
	bool process(const std::vector<float>& pcm, std::vector<Span>& spans, bool eof);
	void reset(uint64_t base = 0);
	uint64_t position() const { return position_; }

private:
	whisper_vad_context* ctx_ = nullptr;
	std::vector<float> carry_;
	uint64_t position_ = 0;
	SpanTracker tracker_;
};

}  // namespace stt
