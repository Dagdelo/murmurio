// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Frames on the sidecar's stdin and stdout: u32 length (little endian) | u8 type | payload.
// `length` counts the type byte and the payload, so it is at least 1 and at most kMaxFrameBytes.
#pragma once

#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace stt {

constexpr uint32_t kMaxFrameBytes = 1u << 20;

// Host to sidecar.
constexpr uint8_t kLoad = 0x01;
constexpr uint8_t kVad = 0x02;
constexpr uint8_t kDecode = 0x03;
constexpr uint8_t kReset = 0x04;
constexpr uint8_t kCancel = 0x05;
constexpr uint8_t kPing = 0x06;
constexpr uint8_t kOpen = 0x07;

// Sidecar to host.
constexpr uint8_t kReady = 0x81;
constexpr uint8_t kVadResult = 0x82;
constexpr uint8_t kResult = 0x83;
constexpr uint8_t kCancelled = 0x84;
constexpr uint8_t kError = 0x85;
constexpr uint8_t kPong = 0x86;
constexpr uint8_t kOpened = 0x87;
constexpr uint8_t kResetAck = 0x88;

struct Frame {
	uint8_t type = 0;
	std::vector<uint8_t> payload;
};

// Appends a frame to `out`. Returns false when the payload would not fit in kMaxFrameBytes.
bool encode_frame(uint8_t type, const std::vector<uint8_t>& payload, std::vector<uint8_t>& out);

// Incremental parser for a byte stream. Feed it whatever arrived; it yields whole frames.
class FrameParser {
public:
	enum class Status { NeedMore, Frame, Invalid };

	void feed(const uint8_t* data, size_t size);
	// Pops the next whole frame into `frame`. After Invalid the stream cannot be resynchronised.
	Status next(Frame& frame);

private:
	std::vector<uint8_t> buffer_;
	size_t offset_ = 0;
	bool invalid_ = false;
};

// Little-endian writers and a bounds-checked reader for payloads.
class Writer {
public:
	void u8(uint8_t v) { bytes.push_back(v); }
	void u16(uint16_t v);
	void u32(uint32_t v);
	void u64(uint64_t v);
	void f32(float v);
	void str8(const std::string& s);
	void str16(const std::string& s);
	std::vector<uint8_t> bytes;
};

class Reader {
public:
	Reader(const uint8_t* data, size_t size) : data_(data), size_(size) {}
	bool u8(uint8_t& v);
	bool u16(uint16_t& v);
	bool u32(uint32_t& v);
	bool u64(uint64_t& v);
	bool str8(std::string& s);
	bool str16(std::string& s);
	// Reads `count` little-endian i16 samples as floats in [-1, 1).
	bool pcm_rest(std::vector<float>& samples);
	size_t remaining() const { return size_ - pos_; }

private:
	const uint8_t* data_;
	size_t size_;
	size_t pos_ = 0;
};

}  // namespace stt
