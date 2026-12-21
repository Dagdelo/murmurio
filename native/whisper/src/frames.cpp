// SPDX-License-Identifier: AGPL-3.0-or-later

#include "frames.h"

#include <cstring>

namespace stt {

bool encode_frame(uint8_t type, const std::vector<uint8_t>& payload, std::vector<uint8_t>& out) {
	const uint64_t length = static_cast<uint64_t>(payload.size()) + 1;
	if (length > kMaxFrameBytes) return false;
	const uint32_t n = static_cast<uint32_t>(length);
	out.push_back(static_cast<uint8_t>(n));
	out.push_back(static_cast<uint8_t>(n >> 8));
	out.push_back(static_cast<uint8_t>(n >> 16));
	out.push_back(static_cast<uint8_t>(n >> 24));
	out.push_back(type);
	out.insert(out.end(), payload.begin(), payload.end());
	return true;
}

void FrameParser::feed(const uint8_t* data, size_t size) {
	if (invalid_) return;
	if (offset_ > 0) {
		buffer_.erase(buffer_.begin(), buffer_.begin() + offset_);
		offset_ = 0;
	}
	buffer_.insert(buffer_.end(), data, data + size);
}

FrameParser::Status FrameParser::next(Frame& frame) {
	if (invalid_) return Status::Invalid;
	const size_t available = buffer_.size() - offset_;
	if (available < 4) return Status::NeedMore;
	const uint8_t* p = buffer_.data() + offset_;
	const uint32_t length = static_cast<uint32_t>(p[0]) | (static_cast<uint32_t>(p[1]) << 8) |
	                        (static_cast<uint32_t>(p[2]) << 16) | (static_cast<uint32_t>(p[3]) << 24);
	if (length < 1 || length > kMaxFrameBytes) {
		invalid_ = true;
		return Status::Invalid;
	}
	if (available < 4 + static_cast<size_t>(length)) return Status::NeedMore;
	frame.type = p[4];
	frame.payload.assign(p + 5, p + 4 + length);
	offset_ += 4 + length;
	return Status::Frame;
}

void Writer::u16(uint16_t v) {
	bytes.push_back(static_cast<uint8_t>(v));
	bytes.push_back(static_cast<uint8_t>(v >> 8));
}

void Writer::u32(uint32_t v) {
	for (int shift = 0; shift < 32; shift += 8) bytes.push_back(static_cast<uint8_t>(v >> shift));
}

void Writer::u64(uint64_t v) {
	u32(static_cast<uint32_t>(v));
	u32(static_cast<uint32_t>(v >> 32));
}

void Writer::f32(float v) {
	uint32_t bits;
	std::memcpy(&bits, &v, sizeof bits);
	u32(bits);
}

void Writer::str8(const std::string& s) {
	const size_t n = s.size() > 255 ? 255 : s.size();
	u8(static_cast<uint8_t>(n));
	bytes.insert(bytes.end(), s.begin(), s.begin() + static_cast<std::ptrdiff_t>(n));
}

void Writer::str16(const std::string& s) {
	const size_t n = s.size() > 65535 ? 65535 : s.size();
	u16(static_cast<uint16_t>(n));
	bytes.insert(bytes.end(), s.begin(), s.begin() + static_cast<std::ptrdiff_t>(n));
}

bool Reader::u8(uint8_t& v) {
	if (remaining() < 1) return false;
	v = data_[pos_++];
	return true;
}

bool Reader::u16(uint16_t& v) {
	if (remaining() < 2) return false;
	v = static_cast<uint16_t>(data_[pos_] | (data_[pos_ + 1] << 8));
	pos_ += 2;
	return true;
}

bool Reader::u32(uint32_t& v) {
	if (remaining() < 4) return false;
	v = static_cast<uint32_t>(data_[pos_]) | (static_cast<uint32_t>(data_[pos_ + 1]) << 8) |
	    (static_cast<uint32_t>(data_[pos_ + 2]) << 16) | (static_cast<uint32_t>(data_[pos_ + 3]) << 24);
	pos_ += 4;
	return true;
}

bool Reader::u64(uint64_t& v) {
	uint32_t lo, hi;
	if (remaining() < 8 || !u32(lo) || !u32(hi)) return false;
	v = lo | (static_cast<uint64_t>(hi) << 32);
	return true;
}

bool Reader::str8(std::string& s) {
	uint8_t n;
	if (!u8(n) || remaining() < n) return false;
	s.assign(reinterpret_cast<const char*>(data_ + pos_), n);
	pos_ += n;
	return true;
}

bool Reader::str16(std::string& s) {
	uint16_t n;
	if (!u16(n) || remaining() < n) return false;
	s.assign(reinterpret_cast<const char*>(data_ + pos_), n);
	pos_ += n;
	return true;
}

bool Reader::pcm_rest(std::vector<float>& samples) {
	if (remaining() % 2 != 0) return false;
	const size_t count = remaining() / 2;
	samples.resize(count);
	for (size_t i = 0; i < count; i++) {
		const int16_t v = static_cast<int16_t>(data_[pos_] | (data_[pos_ + 1] << 8));
		samples[i] = static_cast<float>(v) / 32768.0f;
		pos_ += 2;
	}
	return true;
}

}  // namespace stt
