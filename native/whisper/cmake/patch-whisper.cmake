# SPDX-License-Identifier: AGPL-3.0-or-later
# The pinned scheduler checks cancellation only after an entire encoder pass.
# Build a local copy so the downloaded source stays reusable between builds.
set(_whisper_cpp "${whisper_SOURCE_DIR}/src/whisper.cpp")
file(READ "${_whisper_cpp}" _source)
string(SHA256 _hash "${_source}")
if(NOT _hash STREQUAL "891168a838301bd2baa5e8b87422a854dafeeb7da914d40a2e4c6bf33ff448ed")
	message(FATAL_ERROR "Check scheduled abort support in the new whisper.cpp before updating patch-whisper.cmake")
endif()

string(REPLACE "bool   sched_reset = true) {"
	"bool   sched_reset = true, ggml_abort_callback abort_callback = nullptr, void * abort_data = nullptr) {"
	_source "${_source}")
string(REPLACE "ggml_graph_compute_helper(sched, gf, n_threads)"
	"ggml_graph_compute_helper(sched, gf, n_threads, true, abort_callback, abort_callback_data)"
	_source "${_source}")

set(_compute "    const bool t = (ggml_backend_sched_graph_compute(sched, graph) == GGML_STATUS_SUCCESS);")
string(REPLACE "${_compute}" [=[
    const auto set_abort = [sched](ggml_abort_callback callback, void * data) {
        for (int i = 0; i < ggml_backend_sched_get_n_backends(sched); ++i) {
            auto backend = ggml_backend_sched_get_backend(sched, i);
            auto dev = ggml_backend_get_device(backend);
            auto reg = dev ? ggml_backend_dev_backend_reg(dev) : nullptr;
            if (!reg) continue;
            auto set = (ggml_backend_set_abort_callback_t) ggml_backend_reg_get_proc_address(reg, "ggml_backend_set_abort_callback");
            if (set) set(backend, callback, data);
        }
    };
    if (abort_callback) set_abort(abort_callback, abort_data);
    const bool t = (ggml_backend_sched_graph_compute(sched, graph) == GGML_STATUS_SUCCESS);
    if (abort_callback) set_abort(nullptr, nullptr);]=] _source "${_source}")

include("${CMAKE_CURRENT_LIST_DIR}/encoder-device.cmake")
# MurmurIO v2. The pinned decoder reads row zero without fetching it, so it
# can classify the preceding job. Fetch and score only this prompt's SOT row.
set(_prep "                whisper_batch_prep_legacy(state->batch, prompt.data(), prompt.size(), 0, 0);")
string(REPLACE "${_prep}" "${_prep}
                const size_t sot = prompt.size() - prompt_init.size();
                state->batch.logits[sot] = 1;" _source "${_source}")
string(REPLACE [=[whisper_compute_logprobs(state->logits, n_logits, logprobs);
                    whisper_compute_probs(state->logits, n_logits, logprobs, probs);]=]
	[=[const auto first = state->logits.begin() + sot * n_logits;
                    const std::vector<float> sot_logits(first, first + n_logits);
                    whisper_compute_logprobs(sot_logits, n_logits, logprobs);
                    whisper_compute_probs(sot_logits, n_logits, logprobs, probs);]=] _source "${_source}")

# CPU windows change the flash-attention padding and layer stride. Zero any
# previous window's keys and values before changing the layout.
set(_ctx "    state->exp_n_audio_ctx = params.audio_ctx;")
string(REPLACE "${_ctx}" [=[    if (ctx->params.flash_attn && state->exp_n_audio_ctx != params.audio_ctx) {
        ggml_backend_buffer_clear(state->kv_pad.buffer, 0);
        ggml_backend_buffer_clear(state->kv_cross.buffer, 0);
    }
    state->exp_n_audio_ctx = params.audio_ctx;]=] _source "${_source}")

set(_patched "${CMAKE_CURRENT_BINARY_DIR}/whisper-cancellable.cpp")
file(CONFIGURE OUTPUT "${_patched}" CONTENT "@_source@" @ONLY NEWLINE_STYLE UNIX)
get_target_property(_sources whisper SOURCES)
if(NOT "whisper.cpp" IN_LIST _sources)
	message(FATAL_ERROR "The whisper target no longer builds whisper.cpp. Check the cancellation patch.")
endif()
list(TRANSFORM _sources REPLACE "^whisper[.]cpp$" "${_patched}")
set_property(TARGET whisper PROPERTY SOURCES "${_sources}")
