# SPDX-License-Identifier: AGPL-3.0-or-later
# The source guard in patch-whisper.cmake covers these edits too.
string(REPLACE "struct whisper_state {" [=[
struct whisper_state {
    ggml_backend_dev_t murmurio_device = nullptr;]=] _source "${_source}")

# Sample the first encoder matrix multiply after graph allocation. READY also
# requires the whole warm-up decode to complete successfully.
set(_encoder "        auto & sched = wstate.sched_encode.sched;")
string(FIND "${_source}" "${_encoder}" _start)
string(SUBSTRING "${_source}" 0 ${_start} _before_encoder)
string(SUBSTRING "${_source}" ${_start} -1 _encoder_and_rest)
string(FIND "${_encoder_and_rest}" "        if (!ggml_graph_compute_helper(" _compute_pos)
string(SUBSTRING "${_encoder_and_rest}" 0 ${_compute_pos} _allocation)
string(SUBSTRING "${_encoder_and_rest}" ${_compute_pos} -1 _compute_and_rest)
set(_observe [=[
        if (!wstate.murmurio_device) {
            for (int i = 0; i < ggml_graph_n_nodes(gf); ++i) {
                auto node = ggml_graph_node(gf, i);
                if (node->op != GGML_OP_MUL_MAT) continue;
                auto backend = ggml_backend_sched_get_tensor_backend(sched, node);
                if (backend) wstate.murmurio_device = ggml_backend_get_device(backend);
                break;
            }
        }
]=])
string(CONCAT _source "${_before_encoder}" "${_allocation}" "${_observe}" "${_compute_and_rest}")
string(APPEND _source [=[

extern "C" WHISPER_API ggml_backend_dev_t murmurio_encoder_device(whisper_context * ctx) {
    return ctx->state ? ctx->state->murmurio_device : nullptr;
}
]=])
