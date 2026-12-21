#define NOMINMAX
#include <windows.h>
#include <nemo_speech/diar.h>

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <fstream>
#include <memory>
#include <stdexcept>
#include <string_view>
#include <vector>

using Clock = std::chrono::steady_clock;
constexpr int rate = 16000;

static auto elapsed(Clock::time_point start) {
    return std::chrono::duration_cast<std::chrono::milliseconds>(Clock::now() - start).count();
}

template <typename T>
static auto own(T* handle, void (*destroy)(T*)) {
    return std::unique_ptr<T, decltype(destroy)>(handle, destroy);
}

static void check(nemo_speech_asr_status status) {
    if (status == NEMO_SPEECH_ASR_OK) return;
    const char* error = nemo_speech_asr_last_error();
    throw std::runtime_error(error ? error : "NeMo SDK error");
}

static std::vector<float> jfk() {
    // The launcher pins the exact WAV, including its LIST chunk and 78-byte header.
    std::ifstream file("jfk.wav", std::ios::binary);
    std::vector<int16_t> pcm(11 * rate);
    if (!file.seekg(78).read(reinterpret_cast<char*>(pcm.data()), pcm.size() * 2) ||
        file.peek() != EOF) throw std::runtime_error("unexpected JFK fixture");
    std::vector<float> samples(pcm.size());
    std::transform(pcm.begin(), pcm.end(), samples.begin(), [](auto v) { return v / 32768.f; });
    return samples;
}

static void asr(const std::vector<float>& samples, int context, int device) {
    nemo_speech_asr_backend_config backend{sizeof(backend), device};
    nemo_speech_asr_model_config model{sizeof(model), "../asr.gguf"};
    nemo_speech_asr_streaming_config streaming{sizeof(streaming), 0.16f, 1.92f, 1.92f, context};
    nemo_speech_asr_endpointing_config endpoint{sizeof(endpoint), false, false, 800};
    nemo_speech_asr_recognizer_config cfg{sizeof(cfg), &backend, &model, &streaming};
    cfg.endpointing = &endpoint;
    nemo_speech_asr_recognizer* raw = nullptr;
    check(nemo_speech_asr_create(&cfg, &raw));
    auto recognizer = own(raw, &nemo_speech_asr_destroy);
    auto open = [&](const char* language) {
        auto opts = nemo_speech_asr_recognition_options_default();
        opts.language_code = language;
        opts.interim_results = opts.enable_word_time_offsets = true;
        nemo_speech_asr_stream* stream = nullptr;
        check(nemo_speech_asr_streaming_recognize(raw, &opts, &stream));
        return own(stream, &nemo_speech_asr_stream_close);
    };
    auto stream = open("en-US");
    const size_t chunk = (context + 1) * 1280;
    if (context == 1) {
        // Abandon another language on this recognizer without flushing a final.
        auto cancelled = open("pt-BR");
        check(nemo_speech_asr_stream_push_f32(cancelled.get(), samples.data(), chunk, rate));
        cancelled.reset();
        std::puts("pt-BR stream closed without finish");
    }

    const auto start = Clock::now();
    size_t pushed = 0, words = 0;
    int partials = 0, finals = 0;
    long long first = -1, first_audio = -1;
    auto drain = [&] {
        for (;;) {
            nemo_speech_asr_result* result = nullptr;
            check(nemo_speech_asr_stream_next(stream.get(), &result));
            if (!result) break;
            auto owner = own(result, &nemo_speech_asr_result_destroy);
            const char* text = nemo_speech_asr_result_transcript(result, 0);
            if (!nemo_speech_asr_result_is_final(result) && text && *text && first < 0) {
                first = elapsed(start);
                first_audio = pushed * 1000 / rate;
            }
            if (nemo_speech_asr_result_is_final(result)) {
                ++finals;
                if (!text || !*text) throw std::runtime_error("empty final");
                words = nemo_speech_asr_result_word_count(result, 0);
                size_t timed = 0, tagged = 0;
                for (size_t i = 0; i < words; ++i) {
                    auto begin = nemo_speech_asr_result_word_start_time(result, 0, i);
                    auto end = nemo_speech_asr_result_word_end_time(result, 0, i);
                    if (begin >= 0 && end > begin && end <= 11000) ++timed;
                    if (nemo_speech_asr_result_word_speaker_tag(result, 0, i)) ++tagged;
                }
                std::printf("timed_words=%zu tagged_words=%zu language_codes=%zu first_locale=%s\n",
                            timed, tagged, nemo_speech_asr_result_language_count(result, 0),
                            nemo_speech_asr_result_language_code(result, 0, 0));
            } else {
                ++partials;
            }
        }
    };
    while (pushed < samples.size()) {
        const auto count = std::min(chunk, samples.size() - pushed);
        check(nemo_speech_asr_stream_push_f32(stream.get(), samples.data() + pushed, count, rate));
        pushed += count;
        drain();
    }
    check(nemo_speech_asr_stream_finish(stream.get()));
    drain();
    std::printf("en-US context=%d chunk_ms=%zu first_audio_ms=%lld first_wall_ms=%lld "
                "drained_wall_ms=%lld partials=%d finals=%d words=%zu\n",
                context, chunk / 16, first_audio, first, elapsed(start), partials, finals, words);
    if (first < 0 || !partials || finals != 1 || !words)
        throw std::runtime_error("expected interim text and one nonempty final");
}

static void diar(const std::vector<float>& samples, int device) {
    nemo_speech_diar_model_config cfg{sizeof(cfg), "../diar.gguf", device, "v3-streaming"};
    cfg.left_context_frames = -1;
    nemo_speech_diar_model* raw = nullptr;
    check(nemo_speech_diar_create(&cfg, &raw));
    auto model = own(raw, &nemo_speech_diar_destroy);
    const auto slots = nemo_speech_diar_num_speakers(raw);
    const auto seconds = nemo_speech_diar_seconds_per_frame(raw);
    if (slots != 8 || std::abs(seconds - 0.01) > 1e-6)
        throw std::runtime_error("unexpected diarizer geometry");
    nemo_speech_diar_stream* stream = nullptr;
    check(nemo_speech_diar_stream_open(raw, &stream));
    auto owner = own(stream, &nemo_speech_diar_stream_close);
    nemo_speech_diar_segment segments[128];
    size_t count = 0;
    auto read = [&] {
        check(nemo_speech_diar_segments(stream, nullptr, segments, std::size(segments), &count));
        for (size_t i = 0; i < count; ++i) {
            const auto& s = segments[i];
            if (s.speaker < 1 || s.speaker > slots ||
                !(0 <= s.start_time && s.start_time < s.end_time && s.end_time <= 11 + seconds))
                throw std::runtime_error("invalid speaker segment");
        }
    };
    const auto start = Clock::now();
    constexpr size_t chunk = 2560;
    for (size_t i = 0; i < samples.size(); i += chunk) {
        check(nemo_speech_diar_stream_push_f32(stream, samples.data() + i,
                                              std::min(chunk, samples.size() - i), rate));
        read();
    }
    check(nemo_speech_diar_stream_finish(stream));
    read();
    std::printf("v3-streaming slots=%d frame_ms=%.0f frames=%lld segments=%zu drained_wall_ms=%lld\n",
                slots, seconds * 1000, nemo_speech_diar_frame_count(stream), count, elapsed(start));
    if (!count || std::abs(nemo_speech_diar_frame_count(stream) * seconds - 11) > 0.011)
        throw std::runtime_error("missing speaker segments or incorrect grid duration");
}

int main(int argc, char** argv) try {
    if (argc != 3 || !SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_APPLICATION_DIR |
                                               LOAD_LIBRARY_SEARCH_SYSTEM32)) return 1;
    std::string_view profile = argv[1], backend = argv[2];
    if (backend != "cpu" && backend != "cuda") return 1;
    const int device = backend == "cpu" ? -1 : 0;
    if (profile == "diar") diar(jfk(), device);
    else if (profile == "1" || profile == "0" || profile == "3") asr(jfk(), profile[0] - '0', device);
    else return 1;
    const bool cuda = GetModuleHandleW(L"ggml-cuda.dll") != nullptr;
    if (!GetModuleHandleW(L"ggml-cpu.dll") || cuda != (device == 0) ||
        GetModuleHandleW(L"ggml-vulkan.dll")) throw std::runtime_error("unexpected backend");
    std::printf("sdk=%s loaded=ggml-cpu.dll%s\n", nemo_speech_asr_version(), cuda ? ",ggml-cuda.dll" : "");
    if (cuda) {
        // Let the parent sample this process's GPU counters before Windows removes them.
        std::fclose(stdout);
        std::getchar();
    }
} catch (const std::exception& e) {
    std::fprintf(stderr, "%s\n", e.what());
    return 1;
}
