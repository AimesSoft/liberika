#include <pulse/pulseaudio.h>
#include <pulse/timeval.h>
#include <stdint.h>
#include <stdlib.h>

typedef void (*ErikaPulseFill)(void *, float *, size_t);
typedef uint64_t (*ErikaPulseRecovery)(void *, int, int);

/* Recovery event ABI shared with linux.rs. Rust owns the backoff policy. */
enum { LOST, RETRY, RESTORED };
enum Connection { OPENING, READY, WAITING, RECONNECTING, FAILED };

typedef struct ErikaPulse {
    pa_threaded_mainloop *loop;
    pa_mainloop_api *api;
    pa_time_event *timer;
    pa_context *context;
    pa_stream *stream;
    pa_sample_spec spec;
    enum Connection state;
    int started;
    int running;
    int error;
    ErikaPulseFill fill;
    ErikaPulseRecovery recovery;
    void *userdata;
} ErikaPulse;

static void connect_server(ErikaPulse *output);

/* The timer belongs to the loop, not the disposable server connection. It
   bounds each handshake and wakes retries even with a full PCM queue. */
static void arm(ErikaPulse *output, pa_usec_t delay) {
    struct timeval tv;
    pa_gettimeofday(&tv);
    output->api->time_restart(output->timer, pa_timeval_add(&tv, delay));
}

static int context_error(ErikaPulse *output) {
    int error = output->context ? pa_context_errno(output->context) : PA_ERR_INTERNAL;
    return error ? error : PA_ERR_BADSTATE;
}

static void lost(ErikaPulse *output, int error) {
    if (output->state == WAITING || output->state == FAILED)
        return;
    output->error = error;
    /* Initial configuration reports its error to the caller immediately. */
    if (output->state == OPENING) {
        output->state = FAILED;
        pa_threaded_mainloop_signal(output->loop, 0);
        return;
    }
    pa_usec_t delay = output->recovery(output->userdata, LOST, error);
    if (delay) {
        output->state = WAITING;
        arm(output, delay);
    } else {
        output->state = FAILED;
        output->api->time_restart(output->timer, NULL);
    }
}

/* Run only from the retry timer or after the mainloop has stopped. Never
   destroy a connection while handling one of its own callbacks. */
static void disconnect_server(ErikaPulse *output) {
    if (output->context)
        pa_context_set_state_callback(output->context, NULL, NULL);
    if (output->stream) {
        pa_stream_set_state_callback(output->stream, NULL, NULL);
        pa_stream_set_write_callback(output->stream, NULL, NULL);
        pa_stream_set_underflow_callback(output->stream, NULL, NULL);
        pa_stream_disconnect(output->stream);
        pa_stream_unref(output->stream);
        output->stream = NULL;
    }
    if (output->context) {
        pa_context_disconnect(output->context);
        pa_context_unref(output->context);
        output->context = NULL;
    }
}

static void timer_elapsed(pa_mainloop_api *api, pa_time_event *event,
                          const struct timeval *when, void *data) {
    (void)api;
    (void)event;
    (void)when;
    ErikaPulse *output = data;
    if (output->state == WAITING) {
        disconnect_server(output);
        output->state = RECONNECTING;
        output->recovery(output->userdata, RETRY, output->error);
        connect_server(output);
    } else if (output->state == OPENING || output->state == RECONNECTING) {
        lost(output, PA_ERR_TIMEOUT);
    }
}

static void write_audio(pa_stream *stream, size_t requested, void *data) {
    ErikaPulse *output = data;
    if (output->state != READY || requested == 0)
        return;
    const size_t frame_bytes = pa_frame_size(&output->spec);
    requested -= requested % frame_bytes;
    /* begin_write can return less than the server requested. Submit each
       complete chunk before reserving another, without splitting frames. */
    while (requested > 0 && output->state == READY) {
        void *buffer = NULL;
        size_t length = requested;
        if (pa_stream_begin_write(stream, &buffer, &length) < 0) {
            lost(output, context_error(output));
            return;
        }
        if (!buffer || length > requested) {
            pa_stream_cancel_write(stream);
            lost(output, PA_ERR_INVALID);
            return;
        }
        length -= length % frame_bytes;
        if (length == 0) {
            pa_stream_cancel_write(stream);
            return;
        }
        output->fill(output->userdata, buffer, length / sizeof(float));
        if (pa_stream_write(stream, buffer, length, NULL, 0, PA_SEEK_RELATIVE) < 0) {
            lost(output, context_error(output));
            return;
        }
        requested -= length;
    }
}

static void control_completed(pa_stream *stream, int success, void *data) {
    ErikaPulse *output = data;
    if (!success && output->stream == stream && output->state == READY)
        lost(output, context_error(output));
}

/* Cork and flush are ordered by the protocol. Waiting for acknowledgement on
   a remote sink would stall the presenter and starve the producer. */
static int submit_control(ErikaPulse *output, int flush) {
    pa_operation *operation = flush
        ? pa_stream_flush(output->stream, control_completed, output)
        : pa_stream_cork(output->stream, !output->running, control_completed, output);
    if (!operation) {
        lost(output, context_error(output));
        return 0;
    }
    pa_operation_unref(operation);
    return 1;
}

static void stream_changed(pa_stream *stream, void *data) {
    ErikaPulse *output = data;
    pa_stream_state_t state = pa_stream_get_state(stream);
    if (!PA_STREAM_IS_GOOD(state)) {
        lost(output, context_error(output));
        return;
    }
    if (state != PA_STREAM_READY ||
        (output->state != OPENING && output->state != RECONNECTING))
        return;
    if (output->running && !submit_control(output, 0))
        return;
    int reconnecting = output->state == RECONNECTING;
    output->api->time_restart(output->timer, NULL);
    output->state = READY;
    output->error = 0;
    if (reconnecting)
        output->recovery(output->userdata, RESTORED, 0);
    else
        pa_threaded_mainloop_signal(output->loop, 0);
}

static pa_buffer_attr playback_buffer(const pa_sample_spec *spec, pa_usec_t target) {
    return (pa_buffer_attr){
        .maxlength = (uint32_t)-1,
        .tlength = (uint32_t)pa_usec_to_bytes(target, spec),
        .prebuf = (uint32_t)pa_usec_to_bytes(target / 2, spec),
        .minreq = (uint32_t)-1,
        .fragsize = (uint32_t)-1,
    };
}

/* The media clock follows callback consumption. Keep the initial queue
   short on healthy sinks and double it at most once per stream if it runs
   dry. Failure to negotiate more space need not interrupt playback. */
static void underflow(pa_stream *stream, void *data) {
    ErikaPulse *output = data;
    if (output->state != READY || !output->running)
        return;
    pa_stream_set_underflow_callback(stream, NULL, NULL);
    pa_buffer_attr attr = playback_buffer(&output->spec, 80000);
    /* A large sink quantum may already require a longer server queue. */
    const pa_buffer_attr *current = pa_stream_get_buffer_attr(stream);
    if (!current || current->tlength >= attr.tlength)
        return;
    pa_operation *op = pa_stream_set_buffer_attr(stream, &attr, NULL, NULL);
    if (op)
        pa_operation_unref(op);
}

static void context_changed(pa_context *context, void *data) {
    ErikaPulse *output = data;
    pa_context_state_t state = pa_context_get_state(context);
    if (!PA_CONTEXT_IS_GOOD(state)) {
        lost(output, context_error(output));
        return;
    }
    if (state != PA_CONTEXT_READY || output->stream ||
        (output->state != OPENING && output->state != RECONNECTING))
        return;
    output->stream = pa_stream_new(context, "Playback", &output->spec, NULL);
    if (!output->stream) {
        lost(output, context_error(output));
        return;
    }
    pa_stream_set_state_callback(output->stream, stream_changed, output);
    pa_stream_set_write_callback(output->stream, write_audio, output);
    pa_stream_set_underflow_callback(output->stream, underflow, output);
    /* Specify server buffering separately from the device latency. */
    pa_buffer_attr attr = playback_buffer(&output->spec, 40000);
    if (pa_stream_connect_playback(output->stream, NULL, &attr,
            PA_STREAM_START_CORKED | PA_STREAM_INTERPOLATE_TIMING |
            PA_STREAM_AUTO_TIMING_UPDATE,
            NULL, NULL) < 0)
        lost(output, context_error(output));
}

static void connect_server(ErikaPulse *output) {
    arm(output, 5 * PA_USEC_PER_SEC);
    output->context = pa_context_new(output->api, "Erika");
    if (!output->context) {
        lost(output, PA_ERR_INTERNAL);
        return;
    }
    pa_context_set_state_callback(output->context, context_changed, output);
    if (pa_context_connect(output->context, NULL, PA_CONTEXT_NOAUTOSPAWN, NULL) < 0)
        lost(output, context_error(output));
}

void erika_pulse_close(ErikaPulse *output) {
    if (!output)
        return;
    /* Join before touching callback resources. Never stop under the lock. */
    if (output->started)
        pa_threaded_mainloop_stop(output->loop);
    if (output->timer)
        output->api->time_free(output->timer);
    disconnect_server(output);
    if (output->loop)
        pa_threaded_mainloop_free(output->loop);
    free(output);
}

ErikaPulse *erika_pulse_open(uint32_t rate, uint8_t channels,
                           ErikaPulseFill fill, ErikaPulseRecovery recovery,
                           void *userdata, int *error) {
    ErikaPulse *output = calloc(1, sizeof(*output));
    *error = PA_ERR_INTERNAL;
    if (!output)
        return NULL;
    output->fill = fill;
    output->recovery = recovery;
    output->userdata = userdata;
    output->spec = (pa_sample_spec){ PA_SAMPLE_FLOAT32NE, rate, channels };
    output->loop = pa_threaded_mainloop_new();
    if (!output->loop)
        goto fail;
    output->api = pa_threaded_mainloop_get_api(output->loop);
    output->timer = output->api->time_new(output->api, NULL, timer_elapsed, output);
    if (!output->timer || pa_threaded_mainloop_start(output->loop) < 0)
        goto fail;
    output->started = 1;
    pa_threaded_mainloop_lock(output->loop);
    connect_server(output);
    while (output->state == OPENING)
        pa_threaded_mainloop_wait(output->loop);
    if (output->state == FAILED) {
        *error = output->error;
        pa_threaded_mainloop_unlock(output->loop);
        goto fail;
    }
    pa_threaded_mainloop_unlock(output->loop);
    *error = 0;
    return output;

fail:
    erika_pulse_close(output);
    return NULL;
}

int erika_pulse_control(ErikaPulse *output, int running, int flush) {
    pa_threaded_mainloop_lock(output->loop);
    /* A replacement stream starts empty and corked. Record the latest
       transport intent even while there is no server to receive commands. */
    output->running = !!running;
    if (output->state == READY)
        submit_control(output, flush);
    int error = output->state == FAILED ? output->error : 0;
    pa_threaded_mainloop_unlock(output->loop);
    return error;
}

uint64_t erika_pulse_latency(ErikaPulse *output) {
    pa_usec_t latency = 0;
    int negative = 0;
    pa_threaded_mainloop_lock(output->loop);
    if (output->state != READY ||
        pa_stream_get_latency(output->stream, &latency, &negative) < 0 || negative)
        latency = 0;
    pa_threaded_mainloop_unlock(output->loop);
    return latency;
}
