// SPDX-License-Identifier: AGPL-3.0-or-later

#include "session.h"
#include "platform.h"

#include <algorithm>
#include <cmath>
#include <codecvt>
#include <locale>

namespace stt {

namespace {

bool language(const std::string& value) {
	return value == "en" || value == "pt";
}

bool valid_text(const std::string& value, size_t limit) {
	if (value.size() > limit * 3 || value.find('\0') != std::string::npos) return false;
	try {
		std::wstring_convert<std::codecvt_utf8_utf16<char16_t>, char16_t> utf16;
		const auto units = utf16.from_bytes(value);
		return utf16.converted() == value.size() && units.size() <= limit && utf16.to_bytes(units) == value;
	} catch (const std::range_error&) {
		return false;
	}
}

bool score(float p) {
	return std::isfinite(p) && p >= 0 && p <= 1;
}

}  // namespace

bool parse_load(Reader& r, LoadRequest& out) {
	uint8_t version, threads, device, beam;
	if (!r.u8(version) || version != kProtocolVersion || !r.u64(out.worker) || !out.worker ||
	    !r.u8(threads) || !threads || threads > 64 || !r.str8(out.language) || !language(out.language) ||
	    !r.u8(device) || device > 3 || !r.u8(beam) || (beam != 1 && beam != 3 && beam != 5) || r.remaining()) {
		return false;
	}
	out.threads = threads;
	out.device = static_cast<Device>(device);
	out.beam_size = beam;
	return true;
}

Session::Session(std::string model_path, std::string vad_path, std::string whisper_commit, bool has_avx2, Send send)
    : model_path_(std::move(model_path)),
      vad_path_(std::move(vad_path)),
      whisper_commit_(std::move(whisper_commit)),
      has_avx2_(has_avx2),
      send_(std::move(send)) {}

Session::~Session() {
	shutdown();
}

void Session::error(const char* code, uint64_t req_id) {
	Writer w;
	w.str8(code);
	w.u64(req_id);
	send_(kError, w.bytes);
}

void Session::handle(const Frame& frame) {
	Reader r(frame.payload.data(), frame.payload.size());
	switch (frame.type) {
		case kPing:
			if (r.remaining()) return error("bad_request");
			send_(kPong, {});
			return;
		case kLoad:
			return on_load(r);
		case kOpen:
			return on_open(r);
		case kVad:
			return on_vad(r);
		case kDecode:
			return on_decode(r);
		case kReset:
			return on_reset(r);
		case kCancel:
			return on_cancel(r);
		default:
			return error("unknown_type");
	}
}

void Session::on_load(Reader& r) {
	LoadRequest load;
	if (!parse_load(r, load)) return error("bad_request");
	if (loaded_) return error("already_loaded");
	if (!has_avx2_) return error("no_avx2");
	// Nemotron has its own ggml runtime. This process supplies only the shared Silero gate.
	const bool vad_only = model_path_ == "--vad-only";
	if (vad_only) {
		if (load.device != Device::Cpu) return error("bad_request");
	} else {
		switch (decoder_.load(model_path_, load.language, load.threads, load.device, load.beam_size)) {
			case LoadStatus::Ok:
				break;
			case LoadStatus::GpuUnavailable:
				return error("gpu_unavailable");
			case LoadStatus::ModelFailed:
				return error("model_load_failed");
		}
	}
	for (Slot& slot : slots_) {
		if (!slot.vad.load(vad_path_, 1)) return error("vad_load_failed");
	}
	const auto model = vad_only ? std::string{} : platform::sha256(model_path_);
	const auto vad = platform::sha256(vad_path_);
	const auto exe = platform::sha256(platform::executable());
	if ((!vad_only && model.empty()) || vad.empty() || exe.empty()) return error("digest_failed");
	loaded_ = true;
	if (!vad_only) worker_ = std::thread([this] { run_worker(); });
	Writer w;
	w.u8(kProtocolVersion);
	w.u64(load.worker);
	w.u8(kSources);
	const uint32_t backend_bit =
	    decoder_.backend() == "CUDA" ? kDecoderCuda : decoder_.backend() == "Vulkan" ? kDecoderVulkan : 0;
	w.u32((has_avx2_ ? 1u : 0) | (decoder_.on_gpu() ? kDecoderGpu | backend_bit : 0));
	w.str8("2.0.0");
	w.str8(whisper_commit_);
	w.str8(vad_only ? "Silero" : decoder_.adapter());
	w.str8(model);
	w.str8(vad);
	w.str8(exe);
	send_(kReady, w.bytes);
}

void Session::on_open(Reader& r) {
	if (!loaded_) return error("not_loaded");
	uint8_t source;
	uint64_t generation, base;
	if (!r.u8(source) || source >= kSources || !r.u64(generation) || !r.u64(base) || r.remaining()) {
		return error("bad_request");
	}
	auto& slot = slots_[source];
	if (slot.active || generation <= slot.generation) return error("stale_stream");
	slot.vad.reset(base);
	slot.generation = generation;
	slot.sequence = 0;
	slot.next = base;
	slot.active = true;
	slot.eof = false;
	Writer w;
	w.u8(source);
	w.u64(generation);
	send_(kOpened, w.bytes);
}

void Session::on_vad(Reader& r) {
	if (!loaded_) return error("not_loaded");
	uint8_t source, eof;
	uint64_t generation, seq, start;
	std::vector<float> pcm;
	if (!r.u8(source) || source >= kSources || !r.u64(generation) || !r.u64(seq) || !r.u64(start) ||
	    !r.u8(eof) || eof > 1 || !r.pcm_rest(pcm) || (pcm.empty() && !eof) ||
	    start > UINT64_MAX - pcm.size() - VadStream::kWindow) return error("bad_request");
	auto& slot = slots_[source];
	if (!slot.active || generation != slot.generation || slot.eof) return error("stale_stream");
	if (seq != slot.sequence || start != slot.next || seq == UINT64_MAX) {
		slot.eof = true;
		slot.vad.reset();
		return error("discontinuity");
	}
	std::vector<Span> spans;
	if (!slot.vad.process(pcm, spans, eof != 0) || spans.size() > 4096) {
		slot.eof = true;
		return error("vad_failed");
	}
	slot.eof = eof != 0;
	slot.next += pcm.size();
	slot.sequence++;
	Writer w;
	w.u8(source);
	w.u64(generation);
	w.u64(seq);
	w.u64(slot.vad.position());
	w.u16(static_cast<uint16_t>(spans.size()));
	for (const Span& span : spans) {
		w.u64(span.start);
		w.u64(span.end);
	}
	send_(kVadResult, w.bytes);
}

Writer Session::identity(const Job& job) {
	Writer w;
	w.u8(job.source);
	w.u64(job.generation);
	w.u64(job.req_id);
	w.u64(job.utterance);
	w.u64(job.base);
	w.u8(job.final);
	w.str8(job.language);
	return w;
}

void Session::on_decode(Reader& r) {
	if (!loaded_) return error("not_loaded");
	if (model_path_ == "--vad-only") return error("vad_only");
	Job job{};
	uint8_t final_flag;
	if (!r.u8(job.source) || job.source >= kSources || !r.u64(job.generation) || !r.u64(job.req_id) ||
	    job.req_id <= last_request_ || !r.u64(job.utterance) || !r.u64(job.base) ||
	    !r.u8(final_flag) || final_flag > 1 || !r.str8(job.language) || !language(job.language) ||
	    !r.str16(job.prompt) || !valid_text(job.prompt, 200) || !r.pcm_rest(job.pcm) || job.pcm.empty() ||
	    job.pcm.size() > 480000 || job.base > UINT64_MAX - job.pcm.size()) {
		return error("bad_request", job.req_id);
	}
	const auto& slot = slots_[job.source];
	if (!slot.active || job.generation != slot.generation) return error("stale_stream", job.req_id);
	job.final = final_flag == 1;
	{
		std::lock_guard<std::mutex> lock(mutex_);
		if (queue_.size() >= kSources * 2) return error("queue_full", job.req_id);
		last_request_ = job.req_id;
		queue_.push_back(std::move(job));
	}
	wake_.notify_one();
}

void Session::cancelled(const Job& job) {
	send_(kCancelled, identity(job).bytes);
}

void Session::on_reset(Reader& r) {
	if (!loaded_) return error("not_loaded");
	uint8_t source;
	uint64_t generation;
	if (!r.u8(source) || source >= kSources || !r.u64(generation) || r.remaining()) return error("bad_request");
	auto& slot = slots_[source];
	if (!slot.active || slot.generation != generation) return error("stale_stream");
	slot.active = false;
	slot.vad.reset();
	std::lock_guard<std::mutex> lock(mutex_);
	for (auto it = queue_.begin(); it != queue_.end();) {
		if (it->source == source) {
			cancelled(*it);
			it = queue_.erase(it);
		} else {
			++it;
		}
	}
	if (running_ && running_->source == source) abort_.store(true);
	Writer w;
	w.u8(source);
	w.u64(generation);
	send_(kResetAck, w.bytes);
}

void Session::on_cancel(Reader& r) {
	uint64_t req_id;
	if (!r.u64(req_id) || !req_id || r.remaining()) return error("bad_request");
	std::lock_guard<std::mutex> lock(mutex_);
	if (running_ && running_->req_id == req_id) {
		abort_.store(true);
		return;
	}
	const auto it = std::find_if(queue_.begin(), queue_.end(), [&](const Job& j) { return j.req_id == req_id; });
	if (it != queue_.end()) {
		cancelled(*it);
		queue_.erase(it);
	}
}

void Session::run_worker() {
	while (true) {
		Job job;
		{
			std::unique_lock<std::mutex> lock(mutex_);
			wake_.wait(lock, [this] { return stopping_ || !queue_.empty(); });
			if (stopping_) return;
			job = std::move(queue_.front());
			queue_.pop_front();
			running_ = &job;
			abort_.store(false);
		}
		const auto result = decoder_.decode(job.pcm, job.prompt, abort_, job.final, job.language);
		std::lock_guard<std::mutex> lock(mutex_);
		running_ = nullptr;
		if (stopping_) return;
		if (result.cancelled || abort_.load()) {
			cancelled(job);
		} else if (!result.ok || !score(result.no_speech_prob) || !valid_text(result.text, 8192) ||
		           result.words.size() > 2048 ||
		           std::any_of(result.words.begin(), result.words.end(), [](const Word& word) {
			           return !valid_text(word.text, 256) || !score(word.p);
		           })) {
			error("decode_failed", job.req_id);
		} else {
			Writer w = identity(job);
			w.f32(result.no_speech_prob);
			w.str16(result.text);
			w.u16(static_cast<uint16_t>(result.words.size()));
			for (const auto& word : result.words) {
				w.str16(word.text);
				w.u32(word.start_ms);
				w.u32(word.end_ms);
				w.f32(word.p);
			}
			send_(kResult, w.bytes);
		}
	}
}

void Session::shutdown() {
	{
		std::lock_guard<std::mutex> lock(mutex_);
		stopping_ = true;
		queue_.clear();
		abort_.store(true);
	}
	wake_.notify_all();
	if (worker_.joinable()) worker_.join();
}

}  // namespace stt
