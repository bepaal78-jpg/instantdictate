// On-demand whisper.cpp sidecar. Lives for exactly one dictation.
//
//   instantdictate-whisper.exe <model.bin> <language|auto>
//
// stdin : u32 sample count, then that many f32 samples (16 kHz mono)
// stdout: frames of  u8 tag, u32 length, payload
//         'R' model loaded and warmed up | 'T' transcript (UTF-8) | 'E' error text
#include "ggml-backend.h"
#include "whisper.h"

#include <algorithm>
#include <cstdint>
#include <cstdio>
#include <fcntl.h>
#include <io.h>
#include <string>
#include <thread>
#include <vector>
#define NOMINMAX
#include <windows.h>

static void send(char tag, const std::string & s) {
    const uint32_t n = (uint32_t) s.size();
    fwrite(&tag, 1, 1, stdout);
    fwrite(&n, 4, 1, stdout);
    fwrite(s.data(), 1, n, stdout);
    fflush(stdout);
}

static int fail(const char * why) {
    send('E', why);
    return 1;
}

static std::string utf8(const wchar_t * w) {
    const int n = WideCharToMultiByte(CP_UTF8, 0, w, -1, nullptr, 0, nullptr, nullptr);
    std::string s(n > 0 ? n - 1 : 0, '\0');
    if (n > 1) WideCharToMultiByte(CP_UTF8, 0, w, -1, s.data(), n, nullptr, nullptr);
    return s;
}

static bool run(whisper_context * ctx, const std::vector<float> & pcm, const std::string & lang, bool warmup) {
    whisper_full_params p = whisper_full_default_params(WHISPER_SAMPLING_GREEDY);
    p.language         = lang.c_str();
    p.n_threads        = std::clamp((int) std::thread::hardware_concurrency() / 2, 1, 8);
    p.print_progress   = false;
    p.print_realtime   = false;
    p.print_special    = false;
    p.print_timestamps = false;
    p.suppress_blank   = true;
    p.suppress_nst     = true;
    // Timestamps steer the 30 s window on long audio; short dictations do not need them.
    p.no_timestamps    = pcm.size() < 28u * WHISPER_SAMPLE_RATE;
    if (warmup) {
        p.language        = "en";
        p.max_tokens      = 1;
        p.temperature_inc = 0.0f;
        p.no_timestamps   = true;
    }
    return whisper_full(ctx, p, pcm.data(), (int) pcm.size()) == 0;
}

int wmain(int argc, wchar_t ** argv) {
    _setmode(_fileno(stdin), _O_BINARY);
    _setmode(_fileno(stdout), _O_BINARY);
    if (argc < 3) return fail("usage");

    whisper_log_set([](ggml_log_level, const char * text, void *) { fputs(text, stderr); }, nullptr);
    ggml_backend_load_all();

    const std::string model = utf8(argv[1]);
    const std::string lang  = utf8(argv[2]);

    whisper_context * ctx = whisper_init_from_file_with_params(model.c_str(), whisper_context_default_params());
    if (!ctx) return fail("model");

    // Compiles the GPU pipelines while the user is still speaking.
    run(ctx, std::vector<float>(WHISPER_SAMPLE_RATE * 11 / 10, 0.0f), lang, true);
    send('R', "");

    uint32_t n = 0;
    if (fread(&n, 4, 1, stdin) != 1 || n == 0 || n > 16000u * 3600u) return 0;
    std::vector<float> pcm(n);
    if (fread(pcm.data(), 4, n, stdin) != n) return 0;
    // whisper.cpp ignores input shorter than one second.
    if (pcm.size() < WHISPER_SAMPLE_RATE * 11 / 10) pcm.resize(WHISPER_SAMPLE_RATE * 11 / 10, 0.0f);

    if (!run(ctx, pcm, lang, false)) return fail("inference");

    std::string text;
    for (int i = 0; i < whisper_full_n_segments(ctx); ++i) text += whisper_full_get_segment_text(ctx, i);
    send('T', text);

    // The process ends here; Windows reclaims all model RAM and VRAM at once.
    fflush(stderr);
    TerminateProcess(GetCurrentProcess(), 0);
    return 0;
}
