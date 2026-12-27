#ifndef ERIKA_FFMPEG_TRANSPORT_H
#define ERIKA_FFMPEG_TRANSPORT_H

#include <libavformat/avformat.h>

typedef struct ErikaTransport ErikaTransport;

/* Only seekable, standalone MPEG-TS inputs need this state. The caller owns
 * the format and must free the index before closing the input. Set require_idr
 * for WebCodecs. Native decoding also accepts AVC recovery points. */
ErikaTransport *erika_transport_create(AVFormatContext *format, int require_idr);
void erika_transport_free(ErikaTransport *ts);
void erika_transport_observe(ErikaTransport *ts, const AVPacket *packet);

/* Times are in microseconds relative to the container start. The lookup
 * returns AV_NOPTS_VALUE when no verified, nearby access point is known. */
int64_t erika_transport_keyframe(const ErikaTransport *ts, int video, int64_t position_us);

/* Returns 1 when positioned, 0 to try the regular seek, or an FFmpeg error. */
int erika_transport_seek(ErikaTransport *ts, int video, int64_t position_us);

#endif
