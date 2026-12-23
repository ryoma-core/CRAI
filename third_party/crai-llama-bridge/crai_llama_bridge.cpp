#include "llama.h"
#include <algorithm>
#include <cstdint>
#include <cstring>
#include <memory>
#include <new>
#include <string>
#include <vector>

#if defined(_WIN32)
#define CRAI_EXPORT extern "C" __declspec(dllexport)
#else
#define CRAI_EXPORT extern "C" __attribute__((visibility("default")))
#endif

struct crai_llama_model { llama_model * value = nullptr; };
struct crai_llama_context { llama_context * value = nullptr; llama_sampler * sampler = nullptr; const llama_vocab * vocab = nullptr; };

CRAI_EXPORT const char * crai_llama_bridge_version() { return "crai-llama-bridge/1"; }
CRAI_EXPORT void * crai_llama_model_load(const char * path, int32_t gpu_layers) {
    if (!path || !*path) return nullptr;
    auto params = llama_model_default_params();
    params.n_gpu_layers = gpu_layers;
    auto * model = llama_model_load_from_file(path, params);
    if (!model) return nullptr;
    auto * handle = new (std::nothrow) crai_llama_model();
    if (!handle) { llama_model_free(model); return nullptr; }
    handle->value = model;
    return handle;
}
CRAI_EXPORT void crai_llama_model_free(void * opaque) {
    auto * handle = static_cast<crai_llama_model *>(opaque);
    if (!handle) return;
    if (handle->value) llama_model_free(handle->value);
    delete handle;
}
CRAI_EXPORT void * crai_llama_context_create(void * opaque, uint32_t context_tokens, int32_t threads) {
    auto * model = static_cast<crai_llama_model *>(opaque);
    if (!model || !model->value || context_tokens == 0) return nullptr;
    auto params = llama_context_default_params();
    params.n_ctx = context_tokens;
    params.n_batch = std::min<uint32_t>(context_tokens, 512);
    params.n_ubatch = std::min<uint32_t>(params.n_batch, 512);
    params.n_threads = std::max<int32_t>(threads, 1);
    params.n_threads_batch = std::max<int32_t>(threads, 1);
    auto * context = llama_init_from_model(model->value, params);
    if (!context) return nullptr;
    auto * handle = new (std::nothrow) crai_llama_context();
    if (!handle) { llama_free(context); return nullptr; }
    handle->value = context;
    handle->vocab = llama_model_get_vocab(model->value);
    handle->sampler = llama_sampler_init_greedy();
    if (!handle->sampler) { llama_free(context); delete handle; return nullptr; }
    return handle;
}
CRAI_EXPORT void crai_llama_context_free(void * opaque) {
    auto * handle = static_cast<crai_llama_context *>(opaque);
    if (!handle) return;
    if (handle->sampler) llama_sampler_free(handle->sampler);
    if (handle->value) llama_free(handle->value);
    delete handle;
}
using crai_token_callback = int32_t (*)(const char *, uint32_t, void *);
using crai_cancel_callback = int32_t (*)(void *);
CRAI_EXPORT int32_t crai_llama_generate(void * opaque, const char * prompt, uint32_t max_tokens,
                                         char * output, uint32_t output_capacity,
                                         uint32_t * output_bytes, uint32_t * prompt_tokens,
                                         uint32_t * generated_tokens, crai_token_callback on_token,
                                         crai_cancel_callback is_cancelled, void * user_data) {
    auto * ctx = static_cast<crai_llama_context *>(opaque);
    if (!ctx || !ctx->value || !prompt || !output || !output_bytes || !prompt_tokens || !generated_tokens) return -1;
    *output_bytes = 0; *prompt_tokens = 0; *generated_tokens = 0;
    const int32_t prompt_len = static_cast<int32_t>(std::strlen(prompt));
    int32_t token_count = -llama_tokenize(ctx->vocab, prompt, prompt_len, nullptr, 0, true, false);
    if (token_count <= 0) return -2;
    std::vector<llama_token> tokens(static_cast<size_t>(token_count));
    token_count = llama_tokenize(ctx->vocab, prompt, prompt_len, tokens.data(), token_count, true, false);
    if (token_count <= 0) return -3;
    *prompt_tokens = static_cast<uint32_t>(token_count);
    auto batch = llama_batch_get_one(tokens.data(), token_count);
    if (llama_decode(ctx->value, batch) != 0) return -4;
    uint32_t written = 0;
    for (uint32_t i = 0; i < max_tokens; ++i) {
        const llama_token token = llama_sampler_sample(ctx->sampler, ctx->value, -1);
        llama_sampler_accept(ctx->sampler, token);
        if (is_cancelled && is_cancelled(user_data)) return 1;
        if (llama_vocab_is_eog(ctx->vocab, token)) break;
        char piece[4096];
        const int32_t piece_size = llama_token_to_piece(ctx->vocab, token, piece, sizeof(piece), 0, true);
        if (piece_size < 0) return -5;
        if (written + static_cast<uint32_t>(piece_size) > output_capacity) return -6;
        if (on_token && on_token(piece, static_cast<uint32_t>(piece_size), user_data) != 0) return -8;
        std::memcpy(output + written, piece, static_cast<size_t>(piece_size));
        written += static_cast<uint32_t>(piece_size);
        ++(*generated_tokens);
        auto next = llama_batch_get_one(const_cast<llama_token *>(&token), 1);
        if (llama_decode(ctx->value, next) != 0) return -7;
    }
    *output_bytes = written;
    return 0;
}
