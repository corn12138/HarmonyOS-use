#include "channel.h"
#include <algorithm>
#include <hilog/log.h>
#include <napi/native_api.h>
#include <multimedia/player_framework/native_avscreen_capture.h>
#include <multimedia/player_framework/native_avcodec_videoencoder.h>
#include <multimedia/player_framework/native_avbuffer.h>
#include <multimedia/player_framework/native_avformat.h>
#include <native_window/external_window.h>

namespace mirror {
namespace {
Channel channel;
OH_AVScreenCapture *capture = nullptr;
OH_AVCodec *encoder = nullptr;
OHNativeWindow *surface = nullptr;
int32_t windowId = 0;
bool encoderRunning = false;
bool captureRequested = false;
bool limitSet = false;

void Stop()
{
    channel.Stop();
    limitSet = false;
    if (capture) {
        if (captureRequested) OH_AVScreenCapture_StopScreenCapture(capture);
        OH_AVScreenCapture_Release(capture);
        capture = nullptr;
        captureRequested = false;
    }
    if (encoder) {
        if (encoderRunning) OH_VideoEncoder_Stop(encoder);
        OH_VideoEncoder_Destroy(encoder);
        encoder = nullptr;
        encoderRunning = false;
    }
    if (surface) {
        OH_NativeWindow_DestroyNativeWindow(surface);
        surface = nullptr;
    }
}

void OnOutput(OH_AVCodec *codec, uint32_t index, OH_AVBuffer *buffer, void *)
{
    OH_AVCodecBufferAttr attr{};
    auto *data = buffer ? OH_AVBuffer_GetAddr(buffer) : nullptr;
    if (!data || OH_AVBuffer_GetBufferAttr(buffer, &attr) != AV_ERR_OK ||
        attr.offset < 0 || attr.size < 0 || attr.offset > OH_AVBuffer_GetCapacity(buffer) ||
        attr.size > OH_AVBuffer_GetCapacity(buffer) - attr.offset) {
        channel.Fail(CaptureError);
    } else {
        channel.Enqueue(data + attr.offset, attr.size);
    }
    if (OH_VideoEncoder_FreeOutputBuffer(codec, index) != AV_ERR_OK) channel.Fail(CaptureError);
}

bool ConfigureEncoder(int w, int h)
{
    encoder = OH_VideoEncoder_CreateByMime("video/avc");
    OH_AVCodecCallback callbacks{
        [](OH_AVCodec *, int32_t, void *) { channel.Fail(CaptureError); },
        [](OH_AVCodec *, OH_AVFormat *, void *) {},
        [](OH_AVCodec *, uint32_t, OH_AVBuffer *, void *) {},
        OnOutput
    };
    if (!encoder || OH_VideoEncoder_RegisterCallback(encoder, callbacks, nullptr) != AV_ERR_OK) return false;
    auto *format = OH_AVFormat_Create();
    if (!format) return false;
    bool configured = OH_AVFormat_SetIntValue(format, OH_MD_KEY_WIDTH, w) &&
        OH_AVFormat_SetIntValue(format, OH_MD_KEY_HEIGHT, h) &&
        OH_AVFormat_SetIntValue(format, OH_MD_KEY_PIXEL_FORMAT, AV_PIXEL_FORMAT_SURFACE_FORMAT) &&
        OH_AVFormat_SetLongValue(format, OH_MD_KEY_BITRATE, 3000000) &&
        OH_AVFormat_SetDoubleValue(format, OH_MD_KEY_FRAME_RATE, 30.0) &&
        OH_AVFormat_SetIntValue(format, OH_MD_KEY_I_FRAME_INTERVAL, 1000) &&
        OH_VideoEncoder_Configure(encoder, format) == AV_ERR_OK;
    OH_AVFormat_Destroy(format);
    if (!configured || OH_VideoEncoder_GetSurface(encoder, &surface) != AV_ERR_OK || !surface ||
        OH_VideoEncoder_Prepare(encoder) != AV_ERR_OK) return false;
    encoderRunning = OH_VideoEncoder_Start(encoder) == AV_ERR_OK;
    return encoderRunning;
}

void OnState(OH_AVScreenCapture *, OH_AVScreenCaptureStateCode state, void *)
{
    OH_LOG_Print(LOG_APP, LOG_INFO, 0x0, "HM_Mirror", "capture state %{public}d", static_cast<int>(state));
    if (state == OH_SCREEN_CAPTURE_STATE_STARTED) {
        channel.Advance(Authorizing, Sharing);
    } else if (state == OH_SCREEN_CAPTURE_STATE_MIC_UNAVAILABLE ||
               state == OH_SCREEN_CAPTURE_STATE_MIC_MUTED_BY_USER ||
               state == OH_SCREEN_CAPTURE_STATE_MIC_UNMUTED_BY_USER) {
        return;
    } else {
        channel.Fail(-100 - static_cast<int>(state));
    }
}

bool Start(int id, int width, int height, bool fullScreen)
{
    if (id < 0 || width < 64 || height < 64 || !channel.Advance(Paired, Authorizing)) return false;
    double scale = std::min(1.0, 1280.0 / std::max(width, height));
    int w = static_cast<int>(width * scale) & ~1;
    int h = static_cast<int>(height * scale) & ~1;
    if (!ConfigureEncoder(w, h)) return false;
    capture = OH_AVScreenCapture_Create();
    if (!capture ||
        OH_AVScreenCapture_SetStateCallback(capture, OnState, nullptr) != AV_SCREEN_CAPTURE_ERR_OK ||
        OH_AVScreenCapture_SetErrorCallback(capture, [](OH_AVScreenCapture *, int32_t, void *) {
            channel.Fail(CaptureError);
        }, nullptr) != AV_SCREEN_CAPTURE_ERR_OK) return false;

    // Keep the ID alive for the lifetime of the capture. Never broaden the target on failure.
    windowId = id;
    OH_AVScreenCaptureConfig config{};
    config.captureMode = fullScreen ? OH_CAPTURE_HOME_SCREEN : OH_CAPTURE_SPECIFIED_WINDOW;
    config.dataType = OH_ORIGINAL_STREAM;
    auto &video = config.videoInfo.videoCapInfo;
    if (!fullScreen) {
        video.missionIDs = &windowId;
        video.missionIDsLen = 1;
    }
    video.videoFrameWidth = w;
    video.videoFrameHeight = h;
    video.videoSource = OH_VIDEO_SOURCE_SURFACE_RGBA;
    if (OH_AVScreenCapture_Init(capture, config) != AV_SCREEN_CAPTURE_ERR_OK ||
        OH_AVScreenCapture_SetMicrophoneEnabled(capture, false) != AV_SCREEN_CAPTURE_ERR_OK ||
        channel.Status() != Authorizing) return false;
    captureRequested = OH_AVScreenCapture_StartScreenCaptureWithSurface(capture, surface) == AV_SCREEN_CAPTURE_ERR_OK;
    return captureRequested;
}

napi_value PrepareJs(napi_env env, napi_callback_info)
{
    Stop();
    auto code = channel.Prepare();
    napi_value result;
    napi_create_string_utf8(env, code.c_str(), code.size(), &result);
    return result;
}

napi_value StartJs(napi_env env, napi_callback_info info)
{
    size_t count = 4;
    napi_value args[4];
    bool fullScreen = false;
    int32_t value[3]{};
    bool ok = napi_get_cb_info(env, info, &count, args, nullptr, nullptr) == napi_ok && count == 4;
    for (size_t i = 0; i < 3 && ok; ++i) {
        ok = napi_get_value_int32(env, args[i], &value[i]) == napi_ok;
    }
    ok = ok && napi_get_value_bool(env, args[3], &fullScreen) == napi_ok &&
        Start(value[0], value[1], value[2], fullScreen);
    if (!ok) Stop();
    napi_value result;
    napi_get_boolean(env, ok, &result);
    return result;
}

napi_value StatusJs(napi_env env, napi_callback_info)
{
    int status = channel.Status();
    if (status != Sharing) limitSet = false;
    if (status == Sharing && !limitSet && capture) {
        OH_AVScreenCapture_SetMaxVideoFrameRate(capture, 30);
        limitSet = true;
    }
    if (status < Idle) {
        OH_LOG_Print(LOG_APP, LOG_WARN, 0x0, "HM_Mirror", "stopped %{public}d", status);
        Stop();
    }
    napi_value result;
    napi_create_int32(env, status, &result);
    return result;
}

napi_value StopJs(napi_env env, napi_callback_info)
{
    Stop();
    napi_value result;
    napi_get_undefined(env, &result);
    return result;
}

napi_value Init(napi_env env, napi_value exports)
{
    napi_property_descriptor properties[] = {
        {"prepare", nullptr, PrepareJs, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"status", nullptr, StatusJs, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"start", nullptr, StartJs, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"stop", nullptr, StopJs, nullptr, nullptr, nullptr, napi_default, nullptr}
    };
    napi_define_properties(env, exports, 4, properties);
    return exports;
}

napi_module module = {1, 0, nullptr, Init, "mirror", nullptr, {nullptr}};
__attribute__((constructor)) void Register() { napi_module_register(&module); }
}
}
