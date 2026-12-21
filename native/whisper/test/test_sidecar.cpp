// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests for the sidecar. The first part needs no model. The second part runs when these are set:
//   TETATET_STT_MODEL  a whisper ggml model      TETATET_STT_VAD   the ggml Silero VAD model
//   TETATET_STT_CLIP   a 16 kHz mono 16-bit WAV  TETATET_STT_EXPECT  a word the transcript must contain
//   TETATET_STT_LANG   language code (default "en")
//   TETATET_STT_DEVICE auto, cpu, gpu or cuda, and TETATET_STT_BEAM 1, 3 or 5 (either sends the extended load)
// CI sets them from the pinned test model and the sample in the pinned whisper.cpp archive.

#include "decoder.h"
#include "frames.h"
#include "ggml-backend.h"
#include "session.h"
#include "vad.h"

#include <algorithm>
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <iterator>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

namespace {

int g_failures = 0;
int g_checks = 0;

#define CHECK(cond)                                                                   \
	do {                                                                                \
		g_checks++;                                                                       \
		if (!(cond)) {                                                                    \
			g_failures++;                                                                   \
			std::fprintf(stderr, "FAIL %s:%d  %s\n", __FILE__, __LINE__, #cond);          \
		}                                                                                 \
	} while (0)

using stt::Frame;
using stt::FrameParser;

std::vector<uint8_t> frame_bytes(uint8_t type, const std::vector<uint8_t>& payload) {
	std::vector<uint8_t> out;
	CHECK(stt::encode_frame(type, payload, out));
	return out;
}

void test_frames() {
	const std::vector<uint8_t> payload = {1, 2, 3};
	const std::vector<uint8_t> bytes = frame_bytes(stt::kPing, payload);
	CHECK(bytes.size() == 4 + 1 + 3);
	CHECK(bytes[0] == 4 && bytes[1] == 0 && bytes[4] == stt::kPing);

	// Fed one byte at a time, then two frames in one read.
	FrameParser parser;
	Frame frame;
	for (size_t i = 0; i < bytes.size(); i++) {
		CHECK(parser.next(frame) == FrameParser::Status::NeedMore);
		parser.feed(&bytes[i], 1);
	}
	CHECK(parser.next(frame) == FrameParser::Status::Frame);
	CHECK(frame.type == stt::kPing && frame.payload == payload);
	std::vector<uint8_t> two = bytes;
	two.insert(two.end(), bytes.begin(), bytes.end());
	parser.feed(two.data(), two.size());
	CHECK(parser.next(frame) == FrameParser::Status::Frame);
	CHECK(parser.next(frame) == FrameParser::Status::Frame);
	CHECK(parser.next(frame) == FrameParser::Status::NeedMore);

	// A zero length is never valid, and neither is more than the cap; the parser stays invalid.
	FrameParser zero;
	const uint8_t zero_bytes[] = {0, 0, 0, 0, 9};
	zero.feed(zero_bytes, sizeof zero_bytes);
	CHECK(zero.next(frame) == FrameParser::Status::Invalid);
	CHECK(zero.next(frame) == FrameParser::Status::Invalid);
	zero.feed(bytes.data(), bytes.size());
	CHECK(zero.next(frame) == FrameParser::Status::Invalid);

	FrameParser huge;
	const uint8_t huge_bytes[] = {1, 0, 0x10, 0, 7};  // 1 MiB + 1
	huge.feed(huge_bytes, sizeof huge_bytes);
	CHECK(huge.next(frame) == FrameParser::Status::Invalid);

	// The cap itself is allowed, one more byte is not.
	std::vector<uint8_t> big(stt::kMaxFrameBytes - 1, 0);
	std::vector<uint8_t> out;
	CHECK(stt::encode_frame(stt::kVad, big, out));
	big.push_back(0);
	out.clear();
	CHECK(!stt::encode_frame(stt::kVad, big, out));
	CHECK(out.empty());
}

void test_reader_writer() {
	stt::Writer w;
	w.u8(7);
	w.u16(0x0102);
	w.u32(0x03040506);
	w.u64(0x0807060504030201ULL);
	w.f32(0.5f);
	w.str8("ola");
	w.str16("mundo");
	stt::Reader r(w.bytes.data(), w.bytes.size());
	uint8_t a;
	uint16_t b;
	uint32_t c;
	std::string s8, s16;
	CHECK(r.u8(a) && a == 7);
	CHECK(r.u16(b) && b == 0x0102);
	CHECK(r.u32(c) && c == 0x03040506);
	uint64_t d;
	CHECK(r.u64(d) && d == 0x0807060504030201ULL);
	CHECK(r.u32(c));  // the float's bits
	CHECK(r.str8(s8) && s8 == "ola");
	CHECK(r.str16(s16) && s16 == "mundo");
	CHECK(r.remaining() == 0);
	CHECK(!r.u8(a) && !r.u16(b) && !r.u32(c) && !r.str8(s8) && !r.str16(s16));

	// A string that claims more bytes than remain is refused.
	const uint8_t lying[] = {9, 'a'};
	stt::Reader liar(lying, sizeof lying);
	CHECK(!liar.str8(s8));

	// An odd PCM byte count is refused; samples scale to [-1, 1).
	const uint8_t odd[] = {0, 0, 0};
	stt::Reader odd_reader(odd, sizeof odd);
	std::vector<float> pcm;
	CHECK(!odd_reader.pcm_rest(pcm));
	const uint8_t even[] = {0x00, 0x80, 0xFF, 0x7F};
	stt::Reader even_reader(even, sizeof even);
	CHECK(even_reader.pcm_rest(pcm) && pcm.size() == 2 && pcm[0] == -1.0f && pcm[1] > 0.99f);

	// Long strings are cut to what their length field can hold.
	stt::Writer cut;
	cut.str8(std::string(300, 'x'));
	CHECK(cut.bytes.size() == 1 + 255);
}

void test_span_tracker() {
	stt::SpanTracker tracker(0.5f, 0.35f);
	const float probs[] = {0.1f, 0.6f, 0.4f, 0.4f, 0.2f, 0.1f, 0.9f};
	// Speech starts at the second window, survives 0.4 (above the off level), ends at 0.2, restarts at the end.
	auto spans = tracker.push(probs, 7, 512, 1000);
	CHECK(spans.size() == 2);
	CHECK(spans[0].start == 1000 + 512 && spans[0].end == 1000 + 4 * 512);
	CHECK(spans[1].start == 1000 + 6 * 512 && spans[1].end == 1000 + 7 * 512);

	// The open span continues into the next call as a new piece, from the base of that call.
	const float more[] = {0.45f, 0.1f};
	spans = tracker.push(more, 2, 512, 1000 + 7 * 512);
	CHECK(spans.size() == 1 && spans[0].start == 1000 + 7 * 512 && spans[0].end == 1000 + 8 * 512);

	// Silence gives no span, and reset forgets the open state: 0.45 alone does not start speech.
	const float quiet[] = {0.1f, 0.2f};
	CHECK(tracker.push(quiet, 2, 512, 0).empty());
	const float edge[] = {0.45f};
	CHECK(tracker.push(edge, 1, 512, 0).empty());
	const float loud[] = {0.9f};
	const uint64_t base = 1ULL << 38;
	spans = tracker.push(loud, 1, 512, base);
	CHECK(spans.size() == 1 && spans[0].start == base && spans[0].end == base + 512);
	tracker.reset();
	CHECK(tracker.push(edge, 1, 512, 0).empty());
	CHECK(tracker.push(nullptr, 0, 512, 0).empty());
}

void test_group_words() {
	using stt::Piece;
	const std::vector<Piece> pieces = {
	    {" Ol", 0, 10, 0.9f}, {"\xC3\xA1", 10, 20, 0.7f}, {" mun", 30, 40, 0.5f}, {"do", 40, 60, 0.5f}, {",", 60, 61, 1.0f}, {"", 0, 0, 0.f}, {"  ", 70, 80, 1.0f}};
	const auto words = stt::group_words(pieces);
	CHECK(words.size() == 2);
	CHECK(words[0].text == "Ol\xC3\xA1" && words[0].start_ms == 0 && words[0].end_ms == 200);
	CHECK(words[0].p > 0.79f && words[0].p < 0.81f);
	CHECK(words[1].text == "mundo," && words[1].start_ms == 300 && words[1].end_ms == 610);
	CHECK(stt::group_words({}).empty());

	// The first piece starts a word even without a leading space; a negative time is clamped.
	const auto first = stt::group_words({{"Oi", -5, 4, 0.8f}});
	CHECK(first.size() == 1 && first[0].text == "Oi" && first[0].start_ms == 0 && first[0].end_ms == 40);

	// A token can have a missing or inverted end. A continuation keeps the latest valid end.
	const auto inverted = stt::group_words({{" Oi", 50, 20, 0.8f}, {" a", 60, -1, 0.8f}});
	CHECK(inverted.size() == 2);
	CHECK(inverted[0].start_ms == 500 && inverted[0].end_ms == 500);
	CHECK(inverted[1].start_ms == 600 && inverted[1].end_ms == 600);
	const auto joined = stt::group_words({{" Ol", 0, 10, 0.9f}, {"a", 10, 20, 0.9f}, {"!", 30, 5, 0.9f}, {".", 3, 4, 0.9f}});
	CHECK(joined.size() == 1 && joined[0].text == "Ola!." && joined[0].end_ms == 200);
}

struct Capture {
	std::mutex mutex;
	std::condition_variable cv;
	std::vector<Frame> frames;

	void push(uint8_t type, const std::vector<uint8_t>& payload) {
		{
			std::lock_guard<std::mutex> lock(mutex);
			frames.push_back({type, payload});
		}
		cv.notify_all();
	}

	bool wait_for(uint8_t type, size_t index, int seconds, Frame& out) {
		std::unique_lock<std::mutex> lock(mutex);
		const auto found = [&] {
			size_t seen = 0;
			for (const Frame& f : frames) {
				if (f.type == type && seen++ == index) {
					out = f;
					return true;
				}
			}
			return false;
		};
		return cv.wait_for(lock, std::chrono::seconds(seconds), found);
	}
};

std::string error_code(const Frame& frame, uint64_t* req_id = nullptr) {
	stt::Reader r(frame.payload.data(), frame.payload.size());
	std::string code;
	uint64_t id = 0;
	r.str8(code);
	r.u64(id);
	if (req_id != nullptr) *req_id = id;
	return code;
}

std::vector<uint8_t> load_payload(uint8_t threads, const std::string& language, uint8_t device = 1, uint8_t beam = 1) {
	stt::Writer w;
	w.u8(2);
	w.u64(42);
	w.u8(threads);
	w.str8(language);
	w.u8(device);
	w.u8(beam);
	return w.bytes;
}

bool parse(const std::vector<uint8_t>& payload, stt::LoadRequest& out) {
	stt::Reader r(payload.data(), payload.size());
	return stt::parse_load(r, out);
}

void test_parse_load() {
	stt::LoadRequest load;
	CHECK(!parse({4, 2, 'p', 't'}, load));
	auto wrong = load_payload(4, "pt");
	wrong.front() = 1;
	CHECK(!parse(wrong, load));
	CHECK(!parse(load_payload(4, "fr"), load));
	CHECK(parse(load_payload(4, "pt"), load));
	CHECK(load.threads == 4 && load.language == "pt" && load.device == stt::Device::Cpu && load.beam_size == 1);

	CHECK(parse(load_payload(2, "pt", 0, 5), load) && load.device == stt::Device::Auto && load.beam_size == 5);
	CHECK(parse(load_payload(2, "pt", 1, 3), load) && load.device == stt::Device::Cpu && load.beam_size == 3);
	CHECK(parse(load_payload(2, "pt", 2, 1), load) && load.device == stt::Device::Gpu && load.beam_size == 1);

	// Only both extra bytes, with known values, and nothing after them.
	auto one_extra = load_payload(2, "pt");
	one_extra.push_back(0);
	CHECK(!parse(one_extra, load));
	auto three_extra = load_payload(2, "pt", 0, 1);
	three_extra.push_back(0);
	CHECK(!parse(three_extra, load));
	CHECK(parse(load_payload(2, "pt", 3, 1), load) && load.device == stt::Device::Cuda);
	CHECK(!parse(load_payload(2, "pt", 4, 1), load));
	for (uint8_t beam : {0, 2, 4, 6, 255}) CHECK(!parse(load_payload(2, "pt", 0, beam), load));
	CHECK(!parse(load_payload(0, "pt", 0, 1), load));
	CHECK(!parse(load_payload(2, "", 0, 1), load));
}

void test_session_without_a_model() {
	Capture cap;
	Frame out;
	{
		stt::Session session("missing.bin", "missing-vad.bin", "abc", true, [&](uint8_t t, const std::vector<uint8_t>& p) { cap.push(t, p); });
		session.handle({stt::kPing, {}});
		CHECK(cap.wait_for(stt::kPong, 0, 1, out));

		// Everything but ping and load needs a loaded model.
		session.handle({stt::kVad, {}});
		session.handle({stt::kDecode, {}});
		session.handle({stt::kReset, {0}});
		CHECK(cap.wait_for(stt::kError, 2, 1, out) && error_code(out) == "not_loaded");

		session.handle({0x7F, {}});
		CHECK(cap.wait_for(stt::kError, 3, 1, out) && error_code(out) == "unknown_type");

		// Malformed load requests.
		session.handle({stt::kLoad, {}});
		session.handle({stt::kLoad, load_payload(0, "pt")});
		session.handle({stt::kLoad, load_payload(2, "")});
		auto trailing = load_payload(2, "pt");
		trailing.push_back(0);
		session.handle({stt::kLoad, trailing});
		for (size_t i = 4; i < 8; i++) CHECK(cap.wait_for(stt::kError, i, 1, out) && error_code(out) == "bad_request");

		// A model that is not there.
		session.handle({stt::kLoad, load_payload(2, "pt")});
		CHECK(cap.wait_for(stt::kError, 8, 5, out) && error_code(out) == "model_load_failed");
		session.handle({stt::kCancel, {1, 0, 0, 0, 0, 0, 0, 0}});
		session.handle({stt::kCancel, {1}});
		CHECK(cap.wait_for(stt::kError, 9, 1, out) && error_code(out) == "bad_request");

		// A bad extended load, then each device with no model. Only an explicit GPU on a machine without one says
		// gpu_unavailable; Auto and Cpu reach the model and fail on it.
		session.handle({stt::kLoad, load_payload(2, "pt", 0, 2)});
		CHECK(cap.wait_for(stt::kError, 10, 1, out) && error_code(out) == "bad_request");
		session.handle({stt::kLoad, load_payload(2, "pt", 1, 5)});
		CHECK(cap.wait_for(stt::kError, 11, 5, out) && error_code(out) == "model_load_failed");
		session.handle({stt::kLoad, load_payload(2, "pt", 0, 1)});
		CHECK(cap.wait_for(stt::kError, 12, 5, out) && error_code(out) == "model_load_failed");
		session.handle({stt::kLoad, load_payload(2, "pt", 2, 1)});
		CHECK(cap.wait_for(stt::kError, 13, 5, out) &&
		      error_code(out) == (stt::gpu_starts() ? "model_load_failed" : "gpu_unavailable"));
		if (!stt::gpu_starts()) {
			session.handle({stt::kLoad, load_payload(2, "pt", 3, 1)});
			CHECK(cap.wait_for(stt::kError, 14, 5, out) && error_code(out) == "gpu_unavailable");
		}
	}

	Capture no_avx;
	{
		stt::Session session("m", "v", "abc", false, [&](uint8_t t, const std::vector<uint8_t>& p) { no_avx.push(t, p); });
		session.handle({stt::kLoad, load_payload(2, "pt")});
		CHECK(no_avx.wait_for(stt::kError, 0, 1, out) && error_code(out) == "no_avx2");
	}
}

std::vector<uint8_t> read_file(const std::string& path) {
	std::ifstream in(path, std::ios::binary);
	return std::vector<uint8_t>(std::istreambuf_iterator<char>(in), std::istreambuf_iterator<char>());
}

// The samples of a 16 kHz mono 16-bit WAV, as the little-endian bytes the protocol carries.
bool wav_pcm(const std::vector<uint8_t>& wav, std::vector<uint8_t>& pcm) {
	if (wav.size() < 44 || std::string(wav.begin(), wav.begin() + 4) != "RIFF") return false;
	size_t pos = 12;
	while (pos + 8 <= wav.size()) {
		const std::string id(wav.begin() + static_cast<std::ptrdiff_t>(pos), wav.begin() + static_cast<std::ptrdiff_t>(pos) + 4);
		const size_t size = wav[pos + 4] | (wav[pos + 5] << 8) | (wav[pos + 6] << 16) | (static_cast<size_t>(wav[pos + 7]) << 24);
		if (id == "data") {
			const size_t end = std::min(wav.size(), pos + 8 + size);
			pcm.assign(wav.begin() + static_cast<std::ptrdiff_t>(pos) + 8, wav.begin() + static_cast<std::ptrdiff_t>(end));
			return true;
		}
		pos += 8 + size + (size & 1);
	}
	return false;
}

stt::Writer stream(uint8_t source, uint64_t generation) {
	stt::Writer w;
	w.u8(source);
	w.u64(generation);
	return w;
}

constexpr uint64_t base = 1ULL << 35;

stt::Writer identity(uint8_t source, uint64_t id, const std::string& lang) {
	auto w = stream(source, 2);
	w.u64(base + id);
	w.u64(99);
	w.u64(base);
	w.u8(1);
	w.str8(lang);
	return w;
}

void test_vad_only(const std::string& vad) {
	Capture cap;
	Frame out;
	stt::Session session("--vad-only", vad, "pinned", true, [&](uint8_t t, const std::vector<uint8_t>& p) { cap.push(t, p); });
	session.handle({stt::kLoad, load_payload(1, "en", 3)});
	CHECK(cap.wait_for(stt::kError, 0, 1, out) && error_code(out) == "bad_request");
	session.handle({stt::kLoad, load_payload(1, "pt")});
	CHECK(cap.wait_for(stt::kReady, 0, 10, out));
	auto open = stream(0, 1);
	open.u64(base);
	session.handle({stt::kOpen, open.bytes});
	CHECK(cap.wait_for(stt::kOpened, 0, 1, out));
	auto packet = stream(0, 1);
	packet.u64(0);
	packet.u64(base);
	packet.u8(1);
	packet.bytes.resize(packet.bytes.size() + 1026);
	session.handle({stt::kVad, packet.bytes});
	CHECK(cap.wait_for(stt::kVadResult, 0, 1, out));
	session.handle({stt::kDecode, {}});
	CHECK(cap.wait_for(stt::kError, 1, 1, out) && error_code(out) == "vad_only");
}

void test_with_a_model(const std::string& model, const std::string& vad, const std::string& clip) {
	const char* lang_env = std::getenv("TETATET_STT_LANG");
	const std::string language = lang_env != nullptr ? lang_env : "en";
	const char* expect_env = std::getenv("TETATET_STT_EXPECT");
	const std::string expect = expect_env != nullptr ? expect_env : "country";

	std::vector<uint8_t> pcm;
	if (!wav_pcm(read_file(clip), pcm)) {
		CHECK(false && "the clip is not a WAV file");
		return;
	}

	const char* device_env = std::getenv("TETATET_STT_DEVICE");
	const std::string device = device_env != nullptr ? device_env : "cpu";
	const char* beam_env = std::getenv("TETATET_STT_BEAM");
	const uint8_t beam = static_cast<uint8_t>(beam_env != nullptr ? std::atoi(beam_env) : 1);
	const uint8_t device_byte = device == "cuda" ? 3 : device == "gpu" ? 2 : device == "cpu" ? 1 : 0;
	const bool expect_gpu = device == "cuda" || device == "gpu" || (device == "auto" && stt::gpu_starts());

	Capture cap;
	Frame out;
	stt::Session session(model, vad, "pinned", true, [&](uint8_t t, const std::vector<uint8_t>& p) { cap.push(t, p); });
	session.handle({stt::kLoad, load_payload(4, language, device_byte, beam)});
	CHECK(cap.wait_for(stt::kReady, 0, 60, out));
	if (out.type != stt::kReady) return;
	stt::Reader ready(out.payload.data(), out.payload.size());
	uint8_t version = 0;
	uint32_t cpu = 0;
	std::string sidecar_version, commit;
	uint64_t worker;
	uint8_t slots;
	CHECK(ready.u8(version) && version == stt::kProtocolVersion && ready.u64(worker) && worker == 42 &&
	      ready.u8(slots) && slots == 9 && ready.u32(cpu) && (cpu & 1) == 1);
	if (device == "cuda") CHECK(cpu & stt::kDecoderCuda);
	CHECK(((cpu & stt::kDecoderGpu) != 0) == expect_gpu);
	// A GPU decode names exactly its backend; the CPU names none.
	CHECK((cpu & stt::kDecoderGpu) != 0 ? ((cpu & stt::kDecoderCuda) != 0) != ((cpu & stt::kDecoderVulkan) != 0)
	                                    : (cpu & (stt::kDecoderCuda | stt::kDecoderVulkan)) == 0);
	std::fprintf(stderr, "model tests decode on the %s (READY features 0x%x)\n",
	             (cpu & stt::kDecoderCuda) != 0     ? "GPU, CUDA"
	             : (cpu & stt::kDecoderVulkan) != 0 ? "GPU, Vulkan"
	                                                : "CPU",
	             static_cast<unsigned>(cpu));
	CHECK(ready.str8(sidecar_version) && ready.str8(commit) && commit == "pinned");
	std::string adapter, digest;
	CHECK(ready.str8(adapter) && !adapter.empty());
	for (int i = 0; i < 3; ++i) CHECK(ready.str8(digest) && digest.size() == 64);
	CHECK(!ready.remaining());
	session.handle({stt::kLoad, load_payload(4, language)});
	CHECK(cap.wait_for(stt::kError, 0, 5, out) && error_code(out) == "already_loaded");

	auto open = [&](uint8_t source, uint64_t generation) {
		auto w = stream(source, generation);
		w.u64(base);
		session.handle({stt::kOpen, w.bytes});
	};
	for (uint8_t source = 0; source < 9; ++source) {
		open(source, 1);
		CHECK(cap.wait_for(stt::kOpened, source, 1, out) && out.payload == stream(source, 1).bytes);
	}
	open(9, 1);
	CHECK(cap.wait_for(stt::kError, 1, 1, out) && error_code(out) == "bad_request");
	open(0, 2);
	CHECK(cap.wait_for(stt::kError, 2, 1, out) && error_code(out) == "stale_stream");

	// Replay identical 100 ms chunks, including the final incomplete window, across slots and resets.
	std::vector<std::vector<uint8_t>> first_pass;
	size_t responses = 0, resets = 0;
	for (const auto source : {0, 8, 0}) {
		const uint64_t generation = resets == 2 ? 2 : 1;
		uint64_t last = base;
		size_t seen = 0;
		for (size_t at = 0, seq = 0; at < pcm.size(); at += 3200, ++seq) {
			const size_t end = std::min(pcm.size(), at + 3200);
			auto w = stream(source, generation);
			w.u64(seq);
			w.u64(base + at / 2);
			w.u8(end == pcm.size());
			w.bytes.insert(w.bytes.end(), pcm.begin() + at, pcm.begin() + end);
			session.handle({stt::kVad, w.bytes});
			if (!cap.wait_for(stt::kVadResult, responses++, 5, out)) {
				CHECK(false && "expected VAD");
				return;
			}
			stt::Reader r(out.payload.data(), out.payload.size());
			uint8_t src;
			uint64_t gen, got, through;
			uint16_t n = 0;
			CHECK(r.u8(src) && src == source && r.u64(gen) && gen == generation && r.u64(got) && got == seq);
			CHECK(r.u64(through) && through == base + (end == pcm.size() ? end / 2 : end / 1024 * 512) && r.u16(n));
			for (uint16_t i = 0; i < n; ++i) {
				uint64_t start, stop;
				CHECK(r.u64(start) && r.u64(stop) && start >= last && start < stop && stop <= through);
				last = stop;
				seen++;
			}
			std::vector<uint8_t> spans(out.payload.begin() + 9, out.payload.end());
			if (resets == 0) first_pass.push_back(spans);
			else CHECK(first_pass[seq] == spans);
		}
		CHECK(seen > 0);
		if (generation == 1) {
			auto s = stream(source, generation);
			session.handle({stt::kReset, s.bytes});
			CHECK(cap.wait_for(stt::kResetAck, resets++, 1, out) && out.payload == s.bytes);
			open(source, 2);
		}
	}

	auto gap = stream(1, 1);
	gap.u64(1);
	gap.u64(base);
	gap.u8(1);
	session.handle({stt::kVad, gap.bytes});
	CHECK(cap.wait_for(stt::kError, 3, 1, out) && error_code(out) == "discontinuity");
	auto invalid = identity(0, 1, language);
	invalid.str16("\xC0\xAF");
	invalid.u16(0);
	session.handle({stt::kDecode, invalid.bytes});
	CHECK(cap.wait_for(stt::kError, 4, 1, out) && error_code(out) == "bad_request");

	auto decode = [&](uint8_t source, uint64_t id, const std::string& lang) {
		auto w = identity(source, id, lang);
		w.str16("");
		w.bytes.insert(w.bytes.end(), pcm.begin(), pcm.end());
		session.handle({stt::kDecode, w.bytes});
	};
	auto check_id = [&](uint8_t source, uint64_t id, const std::string& lang) {
		const auto expected = identity(source, id, lang).bytes;
		CHECK(out.payload.size() >= expected.size() && std::equal(expected.begin(), expected.end(), out.payload.begin()));
		return expected.size();
	};
	auto cancel = [&](uint64_t id) {
		stt::Writer w;
		w.u64(base + id);
		session.handle({stt::kCancel, w.bytes});
	};

	decode(0, 1, language);
	CHECK(cap.wait_for(stt::kResult, 0, 120, out));
	const auto offset = check_id(0, 1, language);
	if (out.payload.size() < offset) return;
	stt::Reader r(out.payload.data() + offset, out.payload.size() - offset);
	std::string text;
	uint16_t words = 0;
	uint32_t prob_bits;
	CHECK(r.u32(prob_bits) && r.str16(text) && r.u16(words));
	CHECK(text.find(expect) != std::string::npos);
	CHECK(words > 3);
	for (uint16_t i = 0; i < words; i++) {
		std::string word;
		uint32_t start, end, p;
		CHECK(r.str16(word) && r.u32(start) && r.u32(end) && r.u32(p) && start <= end);
	}

	decode(8, 2, "pt");
	decode(0, 3, language);
	cancel(3);
	CHECK(cap.wait_for(stt::kCancelled, 0, 5, out));
	check_id(0, 3, language);
	CHECK(cap.wait_for(stt::kResult, 1, 120, out));
	check_id(8, 2, "pt");
	decode(0, 4, language);
	std::this_thread::sleep_for(std::chrono::milliseconds(10));
	cancel(4);
	CHECK(cap.wait_for(stt::kCancelled, 1, 2, out));
	check_id(0, 4, language);
	decode(0, 5, language);
	CHECK(cap.wait_for(stt::kResult, 2, 120, out));
	check_id(0, 5, language);
	if (out.payload.size() < offset) return;
	stt::Reader after(out.payload.data() + offset, out.payload.size() - offset);
	std::string after_text;
	uint32_t after_prob;
	CHECK(after.u32(after_prob) && after.str16(after_text));
	CHECK(after_text == text);
	CHECK(after_prob == prob_bits);

	// Vary the CPU context size and the preceding slot without changing the replay.
	for (int i = 0; i < 2; ++i) {
		auto other = identity(8, 6 + 2 * i, "pt");
		other.str16(i ? "um teste" : "");
		if (!i) other.bytes.resize(other.bytes.size() + 32000);
		else other.bytes.insert(other.bytes.end(), pcm.begin(), pcm.begin() + std::min<size_t>(96000, pcm.size()));
		session.handle({stt::kDecode, other.bytes});
		CHECK(cap.wait_for(stt::kResult, 3 + 2 * i, 120, out));
		decode(0, 7 + 2 * i, language);
		CHECK(cap.wait_for(stt::kResult, 4 + 2 * i, 120, out));
		check_id(0, 7 + 2 * i, language);
		if (out.payload.size() < offset) return;
		stt::Reader replay(out.payload.data() + offset, out.payload.size() - offset);
		CHECK(replay.u32(after_prob) && replay.str16(after_text));
		CHECK(after_text == text);
		CHECK(after_prob == prob_bits);
	}
}

// Auto takes the GPUs in the order ggml lists them, and ggml lists CUDA before Vulkan: CUDA, Vulkan, CPU.
void test_device_order() {
	bool seen_vulkan = false;
	std::string backend;
	int count = 0;
	for (int i = stt::next_gpu(0, &backend); i >= 0; i = stt::next_gpu(i + 1, &backend)) {
		count++;
		std::fprintf(stderr, "gpu %d is %s\n", i, backend.c_str());
		if (backend == "Vulkan") seen_vulkan = true;
		CHECK(!(backend == "CUDA" && seen_vulkan));
	}
	CHECK((count > 0) == stt::gpu_starts());
}

}  // namespace

int main() {
	ggml_backend_load_all();
	test_frames();
	test_reader_writer();
	test_span_tracker();
	test_group_words();
	test_parse_load();
	test_session_without_a_model();
	test_device_order();

	const char* model = std::getenv("TETATET_STT_MODEL");
	const char* vad = std::getenv("TETATET_STT_VAD");
	const char* clip = std::getenv("TETATET_STT_CLIP");
	if (model != nullptr && vad != nullptr && clip != nullptr) {
		test_vad_only(vad);
		test_with_a_model(model, vad, clip);
	} else {
		std::fputs("model tests skipped: TETATET_STT_MODEL, TETATET_STT_VAD and TETATET_STT_CLIP are not all set\n", stderr);
	}
	std::printf("%d checks, %d failures\n", g_checks, g_failures);
	return g_failures == 0 ? 0 : 1;
}
