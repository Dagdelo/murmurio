// SPDX-License-Identifier: AGPL-3.0-or-later
#define NOMINMAX
#include <windows.h>
#include <pdh.h>
#include <pdhmsg.h>
#include <fcntl.h>
#include <io.h>

#include "frames.h"
#include "platform.h"
#include <nemo_speech/asr.h>

#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <memory>
#include <string_view>

#pragma comment(lib, "pdh.lib")

namespace {

constexpr uint8_t slots = 9;
constexpr size_t rate = 16000;
constexpr auto model_hash = "3fc991d3badad7277c11030a7519832cddaf2057aafed6d4b25147e953a070b1";
constexpr auto commit = "abb0523d8c9cd47737ebf0f6cbe389e5537ff0f8";

void require(bool ok) {
    if (!ok) std::_Exit(5);
}

void check(nemo_speech_asr_status status) {
    require(status == NEMO_SPEECH_ASR_OK);
}

int output;

void send_frame(uint8_t type, const stt::Writer& w) {
    std::vector<uint8_t> bytes;
    require(stt::encode_frame(type, w.bytes, bytes));
    require(_write(output, bytes.data(), static_cast<unsigned>(bytes.size())) == static_cast<int>(bytes.size()));
}

// The C ABI has no backend accessor. Check the pinned DLL's startup line and
// measure this process's 3D/Compute running time around a silent stream.
long long gpu_time() {
    PDH_HQUERY raw = nullptr;
    PDH_HCOUNTER counter = nullptr;
    require(PdhOpenQueryW(nullptr, 0, &raw) == ERROR_SUCCESS);
    std::unique_ptr<void, decltype(&PdhCloseQuery)> query(raw, PdhCloseQuery);
    require(PdhAddEnglishCounterW(raw, L"\\GPU Engine(*)\\Running Time", 0, &counter) == ERROR_SUCCESS);
    if (PdhCollectQueryData(raw) != ERROR_SUCCESS) return -1;
    DWORD bytes = 0, count = 0;
    if (PdhGetRawCounterArrayW(counter, &bytes, &count, nullptr) != PDH_MORE_DATA) return -1;
    std::vector<uint8_t> buffer(bytes);
    auto entries = reinterpret_cast<PDH_RAW_COUNTER_ITEM_W*>(buffer.data());
    if (PdhGetRawCounterArrayW(counter, &bytes, &count, entries) != ERROR_SUCCESS) return -1;
    const auto prefix = L"pid_" + std::to_wstring(GetCurrentProcessId()) + L"_";
    long long total = 0;
    bool found = false;
    for (DWORD i = 0; i < count; ++i) {
        const std::wstring_view name(entries[i].szName);
        const auto& value = entries[i].RawValue;
        if (name.find(prefix) == 0 && (name.find(L"_engtype_3D") != name.npos ||
                                      name.find(L"_engtype_Compute") != name.npos)) {
            if (value.CStatus != PDH_CSTATUS_VALID_DATA && value.CStatus != PDH_CSTATUS_NEW_DATA) return -1;
            found = true;
            total += value.FirstValue;
        }
    }
    return found ? total : -1;
}

// Windows can publish a new process instance or its running time after the SDK returns.
long long gpu_time_after(long long previous) {
    const auto deadline = GetTickCount64() + 1000;
    for (;;) {
        const auto sample = gpu_time();
        if (sample > previous) return sample;
        require(GetTickCount64() < deadline);
        Sleep(25);
    }
}

using Recognizer = std::unique_ptr<nemo_speech_asr_recognizer, decltype(&nemo_speech_asr_destroy)>;

Recognizer create(const std::string& path) {
    nemo_speech_asr_backend_config backend{sizeof(backend), 0};
    nemo_speech_asr_model_config model{sizeof(model), path.c_str()};
    nemo_speech_asr_streaming_config streaming{sizeof(streaming), 0.16f, 1.92f, 1.92f, 1};
    nemo_speech_asr_endpointing_config endpoint{sizeof(endpoint), false, false, 800};
    nemo_speech_asr_recognizer_config cfg{sizeof(cfg), &backend, &model, &streaming};
    cfg.endpointing = &endpoint;
    nemo_speech_asr_recognizer* raw = nullptr;

    int pipe[2];
    char log[8192];
    DWORD mode = PIPE_NOWAIT;
    require(_pipe(pipe, sizeof log, _O_BINARY | _O_NOINHERIT) == 0);
    require(SetNamedPipeHandleState(reinterpret_cast<HANDLE>(_get_osfhandle(pipe[1])), &mode, nullptr, nullptr));
    require(_dup2(pipe[1], 2) == 0 && _close(pipe[1]) == 0);
    check(nemo_speech_asr_create(&cfg, &raw));
    require(raw && std::fflush(stderr) == 0 && _dup2(1, 2) == 0);
    const int count = _read(pipe[0], log, sizeof log);
    require(_close(pipe[0]) == 0 && count > 0);
    require(std::string_view(log, count).find(" head=rnnt backend=CUDA0\n") != std::string_view::npos);
    require(GetModuleHandleW(L"ggml-cuda.dll") && !GetModuleHandleW(L"ggml-vulkan.dll"));
    return Recognizer(raw, nemo_speech_asr_destroy);
}

// LOAD owns the strings and pointer table until every stream closes.
struct Glossary {
    std::vector<std::string> terms;
    std::vector<const char*> phrases;
    nemo_speech_asr_speech_context context{};

    void read(stt::Reader& r) {
        uint16_t count = 0;
        require(r.u16(count) && count <= 100);
        terms.resize(count);
        size_t remaining = 8192;
        for (auto& term : terms) {
            require(r.str16(term) && !term.empty() && term.size() <= 200 && term.size() <= remaining);
            remaining -= term.size();
            wchar_t units[160];
            const int n = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, term.data(),
                                              static_cast<int>(term.size()), units, 160);
            require(n > 0);
            int scalars = 0;
            for (int i = 0; i < n; ++i) {
                const auto ch = units[i];
                // Match the host's control and bidirectional formatting exclusions.
                require(ch >= 0x20 && (ch < 0x7f || ch > 0x9f) && ch != 0x061c &&
                        ch != 0x200e && ch != 0x200f && (ch < 0x2028 || ch > 0x202e) &&
                        (ch < 0x2066 || ch > 0x2069));
                if (!IS_LOW_SURROGATE(ch)) ++scalars;
            }
            require(scalars <= 80);
            phrases.push_back(term.c_str());
        }
        context = {sizeof(context), phrases.data(), phrases.size(), 2.5f};
    }
};

struct Turn {
    std::unique_ptr<nemo_speech_asr_stream, decltype(&nemo_speech_asr_stream_close)> stream{
        nullptr, nemo_speech_asr_stream_close};
    std::vector<float> pcm;
    std::string text;

    void start(nemo_speech_asr_recognizer* recognizer, const std::string& language,
               const Glossary* glossary = nullptr) {
        auto opts = nemo_speech_asr_recognition_options_default();
        opts.language_code = language == "en" ? "en-US" : "pt-BR";
        opts.interim_results = true;
        if (glossary && glossary->context.phrase_count) {
            opts.speech_contexts = &glossary->context;
            opts.speech_context_count = 1;
        }
        nemo_speech_asr_stream* raw = nullptr;
        check(nemo_speech_asr_streaming_recognize(recognizer, &opts, &raw));
        require(raw != nullptr);
        stream.reset(raw);
    }

    void drain(bool finishing) {
        bool final = false;
        for (;;) {
            nemo_speech_asr_result* raw = nullptr;
            check(nemo_speech_asr_stream_next(stream.get(), &raw));
            if (!raw) break;
            std::unique_ptr<nemo_speech_asr_result, decltype(&nemo_speech_asr_result_destroy)> result(
                raw, nemo_speech_asr_result_destroy);
            require(!final);
            final = nemo_speech_asr_result_is_final(raw);
            const char* transcript = nemo_speech_asr_result_transcript(raw, 0);
            const int units = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, transcript, -1, nullptr, 0);
            require(units > 0 && units <= 8193);
            text = transcript;
        }
        require(final == finishing);
    }

    void decode(std::vector<float> samples, bool finish) {
        const size_t previous = pcm.size();
        require(previous <= samples.size() && std::equal(pcm.begin(), pcm.end(), samples.begin()));
        if (previous < samples.size()) {
            pcm = std::move(samples);
            check(nemo_speech_asr_stream_push_f32(stream.get(), pcm.data() + previous, pcm.size() - previous, rate));
            drain(false);
        }
        if (finish) {
            check(nemo_speech_asr_stream_finish(stream.get()));
            drain(true);
        }
    }
};

bool valid_language(const std::string& language) {
    return language == "en" || language == "pt";
}

Recognizer load(stt::Reader& r, const std::string& path, Glossary& english, Glossary& portuguese) {
    uint8_t version, threads, device, beam;
    uint64_t worker = 0;
    std::string language;
    require(r.u8(version) && version == 2 && r.u64(worker) && worker && r.u8(threads) && threads == 12 &&
            r.str8(language) && valid_language(language) && r.u8(device) && device == 3 &&
            r.u8(beam) && beam == 1);
    if (r.remaining()) {
        require(r.u8(version) && version == 1);
        english.read(r);
        portuguese.read(r);
        require(!r.remaining());
    }
    const auto exe_hash = stt::platform::sha256(stt::platform::executable());
    require(!exe_hash.empty() && stt::platform::sha256(path) == model_hash);
    const std::string version_name = nemo_speech_asr_version();
    require(version_name == "nemo-speech-asr 0.3.1");
    auto recognizer = create(path);
    const auto before = gpu_time_after(-1);
    Turn warmup;
    warmup.start(recognizer.get(), language);
    warmup.decode(std::vector<float>(5120), true);
    require(warmup.text.empty());
    gpu_time_after(before);

    stt::Writer w;
    w.u8(2);
    w.u64(worker);
    w.u8(slots);
    w.u32(13);
    w.str8(version_name);
    w.str8(commit);
    w.str8("CUDA0");
    w.str8(model_hash);
    w.str8("");
    w.str8(exe_hash);
    send_frame(stt::kReady, w);
    return recognizer;
}

struct Slot {
    uint64_t generation = 0;
    uint64_t utterance = 0;
    uint64_t base = 0;
    std::string language;
    Turn turn;
};

struct Worker {
    Glossary english, portuguese;
    Recognizer recognizer{nullptr, nemo_speech_asr_destroy};
    Slot sources[slots];
    uint64_t last_request = 0;

    void handle(const stt::Frame& frame, const std::string& path) {
        stt::Reader r(frame.payload.data(), frame.payload.size());
        if (frame.type == stt::kPing) {
            require(!r.remaining());
            return send_frame(stt::kPong, {});
        }
        if (frame.type == stt::kLoad) {
            require(!recognizer);
            recognizer = load(r, path, english, portuguese);
            return;
        }
        require(recognizer != nullptr);
        uint64_t id = 0;
        if (frame.type == stt::kCancel) {
            // The synchronous result is already on the wire. A final can still need this prefix.
            require(r.u64(id) && id && id == last_request && !r.remaining());
            return;
        }

        uint8_t source;
        uint64_t generation = 0;
        require(r.u8(source) && source < slots && r.u64(generation) && generation);
        auto& slot = sources[source];
        require(generation >= slot.generation);
        if (frame.type == stt::kReset) {
            require(!r.remaining());
            slot = {};
            slot.generation = generation;
            return;
        }

        uint64_t utterance = 0, base = 0;
        uint8_t finish = 0;
        std::string language, prompt;
        std::vector<float> samples;
        require(frame.type == stt::kDecode && r.u64(id) && id > last_request &&
                r.u64(utterance) && utterance && r.u64(base) && r.u8(finish) && finish <= 1 &&
                r.str8(language) && valid_language(language) && r.str16(prompt) && prompt.empty() &&
                r.remaining() <= 2 * 16 * rate && r.pcm_rest(samples) && !samples.empty() &&
                base <= UINT64_MAX - samples.size());
        last_request = id;
        if (generation > slot.generation) {
            slot = {};
            slot.generation = generation;
            slot.language = language;
        }
        // A reset leaves the generation retired with no language.
        require(slot.language == language && utterance >= slot.utterance);
        if (utterance > slot.utterance) {
            slot.turn = {};
            slot.turn.start(recognizer.get(), language, language == "en" ? &english : &portuguese);
            slot.utterance = utterance;
            slot.base = base;
        }
        require(slot.turn.stream && slot.base == base);
        slot.turn.decode(std::move(samples), finish != 0);

        stt::Writer w;
        w.u8(source);
        w.u64(generation);
        w.u64(id);
        w.u64(utterance);
        w.u64(base);
        w.u8(finish);
        w.str8(language);
        w.f32(0); // Disabled no-speech guard. NeMo exposes no such score.
        w.str16(slot.turn.text);
        w.u16(0); // RNNT 0.3.1 returns placeholder confidences, including for timed words.
        if (finish) slot.turn = {};
        send_frame(stt::kResult, w);
    }
};

} // namespace

int wmain(int argc, wchar_t** argv) try {
    if (argc != 2) return 2;
    stt::platform::set_binary_stdio();
    stt::platform::restrict_dll_search();
    stt::platform::lower_priority();
    stt::platform::exit_when_parent_dies();
    require(stt::platform::cpu_has_avx2() && !GetEnvironmentVariableW(L"GGML_BACKEND_PATH", nullptr, 0));
    output = _dup(1);
    FILE* discard = nullptr;
    require(output >= 0 && freopen_s(&discard, "NUL", "wb", stdout) == 0);
    const auto path = std::filesystem::path(argv[1]).u8string();
    Worker worker;
    stt::FrameParser parser;
    uint8_t buffer[65536];
    size_t pending = 0;
    while (const auto got = stt::platform::read_stdin(buffer, sizeof buffer)) {
        parser.feed(buffer, got);
        pending += got;
        stt::Frame frame;
        for (;;) {
            const auto status = parser.next(frame);
            if (status == stt::FrameParser::Status::NeedMore) break;
            require(status == stt::FrameParser::Status::Frame);
            pending -= 5 + frame.payload.size();
            worker.handle(frame, path);
        }
    }
    return pending ? 5 : 0;
} catch (...) {
    return 5;
}
