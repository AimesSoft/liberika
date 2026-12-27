import 'dart:async';
import 'dart:typed_data';

import 'package:erika_flutter/erika_flutter.dart';
import 'package:erika_flutter/src/web/erika_web_backend.dart';
import 'package:flutter_test/flutter_test.dart';

class _FakeHandle implements ErikaWebPlayerHandle {
  final StreamController<ErikaWebSignal> controller =
      StreamController<ErikaWebSignal>.broadcast(sync: true);
  final List<String> calls = <String>[];
  final List<Map<String, Object?>> danmakuConfigs = <Map<String, Object?>>[];
  final Map<String, String> texts = <String, String>{};
  final Map<String, Future<String>> fetches = <String, Future<String>>{};
  double time = 0;
  bool destroyed = false;
  ErikaWebMediaInfo info = const ErikaWebMediaInfo(
    duration: 12.5,
    tracks: <ErikaWebTrack>[
      ErikaWebTrack(
        id: 0,
        type: 'video',
        codec: 'h264',
        width: 1920,
        height: 1080,
      ),
      ErikaWebTrack(
        id: 1,
        type: 'audio',
        codec: 'aac',
        language: 'jpn',
        channels: 2,
      ),
      ErikaWebTrack(id: 2, type: 'audio', codec: 'opus', language: 'eng'),
      ErikaWebTrack(id: 3, type: 'subtitle', codec: 'ass', name: 'Signs'),
      ErikaWebTrack(id: 9, type: 'attachment', name: 'font.ttf'),
    ],
    chapters: <ErikaWebChapter>[
      ErikaWebChapter(title: 'Intro', start: 0, end: 5),
      ErikaWebChapter(title: 'Main', start: 5),
    ],
    containerFormat: 'matroska',
    containerBitRate: 4000000,
    videoTrack: 0,
    audioTrack: 1,
    subtitleTrack: 3,
  );
  double volumeValue = 1;
  bool mutedValue = false;
  double delay = 0;
  Object? openError;
  Future<ErikaWebMediaInfo>? nextOpen;
  Object? addSubtitleError;

  @override
  Object get canvas => 'canvas';
  @override
  Stream<ErikaWebSignal> get signals => controller.stream;
  @override
  double get currentTime => time;
  @override
  ({double volume, bool muted}) get volume =>
      (volume: volumeValue, muted: mutedValue);
  @override
  double get subtitleDelay => delay;

  @override
  Future<ErikaWebMediaInfo> open(String uri) async {
    calls.add('open $uri');
    final error = openError;
    if (error != null) throw error;
    final pending = nextOpen;
    nextOpen = null;
    return pending ?? info;
  }

  @override
  Future<void> close() async => calls.add('close');
  @override
  Future<void> play() async => calls.add('play');
  @override
  Future<void> pause() async => calls.add('pause');
  @override
  Future<void> seek(double seconds) async =>
      calls.add('seek ${seconds.toStringAsFixed(1)}');
  @override
  Future<void> setRate(double rate) async => calls.add('rate $rate');
  @override
  void setVolume(double volume) => volumeValue = volume;
  @override
  void setMuted(bool muted) => mutedValue = muted;
  @override
  Future<void> selectAudio(int? id) async => calls.add('audio $id');
  @override
  Future<void> selectSubtitle(int? id) async => calls.add('subtitle $id');
  @override
  Future<String> fetchText(String uri) async {
    final pending = fetches[uri];
    if (pending != null) return pending;
    return texts[uri] ?? 'text of $uri';
  }

  @override
  Future<void> addSubtitle(String text) async {
    calls.add('addSubtitle $text');
    final error = addSubtitleError;
    if (error != null) throw error;
  }

  @override
  Future<void> setSubtitleDelay(double seconds) async => delay = seconds;
  @override
  Future<void> setSubtitleLayout(String layout) async =>
      calls.add('subtitleLayout $layout');
  @override
  Future<void> configureSubtitles({double? scale}) async =>
      calls.add('subtitleScale $scale');
  @override
  Future<int> addDanmaku(String text) async {
    calls.add('addDanmaku $text');
    return 7;
  }

  @override
  Future<void> clearDanmaku() async => calls.add('clearDanmaku');
  @override
  Future<void> sendDanmaku(String text, int color) async =>
      calls.add('sendDanmaku $text ${color.toRadixString(16)}');
  @override
  Future<void> configureDanmaku(Map<String, Object?> options) async =>
      danmakuConfigs.add(options);
  @override
  Future<Map<String, Object?>> setUpscaler(String mode) async {
    calls.add('upscaler $mode');
    return <String, Object?>{
      'requestedMode': mode,
      'activeBackend': 'compute',
      'fallbackCount': 1,
      'upscaledFrames': 30,
    };
  }

  @override
  Future<Map<String, Object?>> getUpscalerStatus() => setUpscaler('fsr1');
  @override
  Future<void> loadUpscalerModel(String name, Uint8List data) async =>
      calls.add('model $name ${data.length}');
  @override
  Future<void> clearUpscalerModel() async => calls.add('clearModel');
  @override
  Future<Uint8List> capture(int? width) async {
    calls.add('capture $width');
    return Uint8List.fromList(<int>[0x89, 0x50]);
  }

  @override
  Future<void> destroy() async {
    destroyed = true;
    await controller.close();
  }
}

class _FakeRuntime implements ErikaWebRuntime {
  final List<_FakeHandle> handles = <_FakeHandle>[];
  Object? createError;

  @override
  Future<ErikaWebPlayerHandle> createPlayer() async {
    final error = createError;
    if (error != null) throw error;
    final handle = _FakeHandle();
    handles.add(handle);
    return handle;
  }
}

void main() {
  late _FakeRuntime runtime;
  late ErikaWebBackend backend;
  late List<ErikaPlayerEvent> events;
  late int id;
  late _FakeHandle handle;

  Future<T?> call<T>(String method, [Map<String, Object?>? args]) async {
    final result = await backend.invokeMethod<T>(method, <String, Object?>{
      'playerId': id,
      ...?args,
    });
    await pumpEventQueue();
    return result;
  }

  setUp(() async {
    runtime = _FakeRuntime();
    backend = ErikaWebBackend(runtime);
    events = <ErikaPlayerEvent>[];
    backend.receiveBroadcastStream().listen(
      (dynamic raw) =>
          events.add(ErikaPlayerEvent.fromMap(raw as Map<dynamic, dynamic>)),
    );
    id = (await backend.invokeMethod<int>('create', <String, Object?>{}))!;
    handle = runtime.handles.single;
  });

  test('create returns distinct positive ids and exposes the canvas', () async {
    expect(id, greaterThan(0));
    expect(backend.canvasOf(id), 'canvas');
    final second = await backend.invokeMethod<int>(
      'create',
      <String, Object?>{},
    );
    expect(second, isNot(id));
  });

  test('create refuses HDR, EDR headroom and packed alpha', () async {
    for (final args in <Map<String, Object?>>[
      {'outputMode': ErikaOutputMode.appleEdr.nativeValue},
      {'outputMode': ErikaOutputMode.extendedLinear.nativeValue},
      {'edrHeadroom': 4.0},
      {'videoAlphaMode': ErikaVideoAlphaMode.packedAlphaRight.nativeValue},
    ]) {
      await expectLater(
        backend.invokeMethod<int>('create', args),
        throwsUnsupportedError,
        reason: '$args',
      );
    }
    // sdr and auto both resolve to SDR on the browser.
    await backend.invokeMethod<int>('create', <String, Object?>{
      'outputMode': ErikaOutputMode.sdr.nativeValue,
    });
    await backend.invokeMethod<int>('create', <String, Object?>{
      'outputMode': ErikaOutputMode.auto.nativeValue,
    });
  });

  test('create applies the requested upscaler and maps modes', () async {
    await backend.invokeMethod<int>('create', <String, Object?>{
      'upscaler': ErikaUpscalerMode.anime4kM.nativeValue,
    });
    expect(runtime.handles.last.calls, <String>['upscaler anime4k_m']);
    await expectLater(
      backend.invokeMethod<int>('create', <String, Object?>{
        'upscaler': ErikaUpscalerMode.metalFxSpatial.nativeValue,
      }),
      throwsUnsupportedError,
    );
  });

  test('a failing runtime surfaces from create', () async {
    runtime.createError = UnsupportedError('no WebCodecs');
    await expectLater(
      backend.invokeMethod<int>('create', <String, Object?>{}),
      throwsUnsupportedError,
    );
  });

  test(
    'open reports opening, ready, duration, tracks and video size',
    () async {
      await call<void>('open', {'uri': 'https://example.test/a.mkv'});
      expect(handle.calls, <String>['open https://example.test/a.mkv']);
      expect(events.map((e) => e.kind), <ErikaEventKind>[
        ErikaEventKind.stateChanged,
        ErikaEventKind.stateChanged,
        ErikaEventKind.durationChanged,
        ErikaEventKind.tracksChanged,
        ErikaEventKind.videoParamsChanged,
      ]);
      expect(events.first.state, ErikaPlaybackState.opening);
      final ready = events.last;
      expect(ready.state, ErikaPlaybackState.ready);
      expect(ready.duration, const Duration(milliseconds: 12500));
      expect(ready.video.width, 1920);
      expect(ready.video.height, 1080);
      expect(ready.tracks.audio, 2);
      expect(ready.tracks.subtitle, 1);
      expect(ready.trackSelection.audio, 1);
      expect(ready.trackSelection.subtitle, 3);
      expect(ready.playerId, id);
    },
  );

  test('open failure reports an error event and rethrows', () async {
    handle.openError = StateError('unsupported codec');
    await expectLater(call<void>('open', {'uri': 'x.mkv'}), throwsStateError);
    await pumpEventQueue();
    expect(events.last.kind, ErikaEventKind.error);
    expect(events.last.state, ErikaPlaybackState.error);
    expect(events.last.error, contains('unsupported codec'));
  });

  test('an open superseded by a newer open fails', () async {
    final slow = Completer<ErikaWebMediaInfo>();
    handle.nextOpen = slow.future;
    final first = call<void>('open', {'uri': 'a.mkv'});
    await call<void>('open', {'uri': 'b.mkv'});
    slow.complete(handle.info);
    await expectLater(first, throwsStateError);
  });

  test('open rejects HTTP headers instead of dropping them', () async {
    await expectLater(
      call<void>('open', {
        'uri': 'https://example.test/a.mp4',
        'httpHeaders': {'Authorization': 'Bearer x'},
      }),
      throwsUnsupportedError,
    );
    expect(handle.calls, isEmpty);
  });

  group('with media open', () {
    setUp(() async {
      await call<void>('open', {'uri': 'a.mkv'});
      events.clear();
      handle.calls.clear();
    });

    test('play/pause signals drive state; position is throttled', () async {
      handle.controller.add(const ErikaWebSignal('play'));
      handle.time = 1.0;
      handle.controller.add(const ErikaWebSignal('timeupdate', time: 1.0));
      handle.controller.add(const ErikaWebSignal('timeupdate', time: 1.02));
      handle.controller.add(const ErikaWebSignal('timeupdate', time: 1.2));
      handle.controller.add(const ErikaWebSignal('pause'));
      handle.controller.add(const ErikaWebSignal('pause'));
      await pumpEventQueue();
      expect(events.map((e) => e.kind), <ErikaEventKind>[
        ErikaEventKind.stateChanged,
        ErikaEventKind.positionChanged,
        ErikaEventKind.positionChanged,
        ErikaEventKind.stateChanged,
      ]);
      expect(events[0].state, ErikaPlaybackState.playing);
      expect(events[1].position, const Duration(seconds: 1));
      expect(events[3].state, ErikaPlaybackState.paused);
    });

    test('ended reports the final position, stopped, then ended', () async {
      handle.controller.add(const ErikaWebSignal('ended'));
      await pumpEventQueue();
      expect(events.map((e) => e.kind), <ErikaEventKind>[
        ErikaEventKind.positionChanged,
        ErikaEventKind.stateChanged,
        ErikaEventKind.ended,
      ]);
      expect(events.last.state, ErikaPlaybackState.stopped);
      expect(events.first.position, const Duration(milliseconds: 12500));
    });

    test('play after the end replays from the start', () async {
      handle.controller.add(const ErikaWebSignal('ended'));
      handle.calls.clear();
      await call<void>('play');
      expect(handle.calls, <String>['seek 0.0', 'play']);
      handle.calls.clear();
      await call<void>('play');
      expect(handle.calls, <String>['play']);
    });

    test('a subtitle downloaded for the previous media is dropped', () async {
      final slow = Completer<String>();
      handle.fetches['https://example.test/late.srt'] = slow.future;
      final pending = call<int>('addExternalSubtitle', {
        'uri': 'https://example.test/late.srt',
      });
      await call<void>('open', {'uri': 'b.mkv'});
      slow.complete('LATE');
      await expectLater(pending, throwsStateError);
      expect(handle.calls.where((c) => c.startsWith('addSubtitle')), isEmpty);
    });

    test('error signals', () async {
      handle.controller.add(const ErikaWebSignal('error', message: 'boom'));
      await pumpEventQueue();
      expect(events.single.kind, ErikaEventKind.error);
      expect(events.single.error, 'boom');
      expect(events.single.status, 3);
    });

    test('transport commands reach the player', () async {
      await call<void>('play');
      await call<void>('pause');
      handle.time = 2.5;
      await call<void>('seek', {'positionMicros': 2500000});
      await call<void>('setPlaybackRate', {'rate': 1.5});
      await call<void>('setVolume', {'volume': 0.25});
      expect(handle.calls, <String>['play', 'pause', 'seek 2.5', 'rate 1.5']);
      expect(handle.volumeValue, 0.25);
      expect(events.single.kind, ErikaEventKind.positionChanged);
      expect(events.single.position, const Duration(milliseconds: 2500));
    });

    test('a seek past the end reports where the runtime landed', () async {
      handle.time = 12.5;
      await call<void>('seek', {'positionMicros': 99000000});
      expect(events.single.position, const Duration(milliseconds: 12500));
    });

    test(
      'stop pauses, rewinds and reports stopped; close reports closed',
      () async {
        await call<void>('stop');
        expect(handle.calls, <String>['pause', 'seek 0.0']);
        expect(events.last.state, ErikaPlaybackState.stopped);
        await call<void>('close');
        expect(events.last.state, ErikaPlaybackState.closed);
        expect(await call<List<dynamic>>('tracks'), isEmpty);
      },
    );

    test('tracks list embedded tracks with kinds and selection', () async {
      final tracks = (await call<List<dynamic>>('tracks'))!
          .map((raw) => ErikaTrackInfo.fromMap(raw as Map))
          .toList();
      expect(tracks.map((t) => t.id), <int>[0, 1, 2, 3]);
      expect(tracks[1].kind, ErikaTrackKind.audio);
      expect(tracks[1].language, 'jpn');
      expect(tracks[1].selected, isTrue);
      expect(tracks[2].selected, isFalse);
      expect(tracks[3].title, 'Signs');
    });

    test('audio selection updates the selection and notifies', () async {
      await call<void>('selectAudioTrack', {'trackId': 2});
      await call<void>('selectAudioTrack', {'trackId': null});
      expect(handle.calls, <String>['audio 2', 'audio null']);
      expect(events.first.kind, ErikaEventKind.trackSelectionChanged);
      expect(events.first.trackSelection.audio, 2);
      expect(events.last.trackSelection.audio, isNull);
    });

    test('external subtitles are retained and re-applied on switch', () async {
      handle.texts['https://example.test/x.srt'] = 'SRT BODY';
      final trackId = (await call<int>('addExternalSubtitle', {
        'uri': 'https://example.test/x.srt',
      }))!;
      expect(trackId, greaterThanOrEqualTo(1 << 20));
      expect(handle.calls, <String>['subtitle null', 'addSubtitle SRT BODY']);
      var tracks = (await call<List<dynamic>>('tracks'))!
          .map((raw) => ErikaTrackInfo.fromMap(raw as Map))
          .toList();
      final external = tracks.singleWhere((t) => t.isExternal);
      expect(external.id, trackId);
      expect(external.title, 'x.srt');
      expect(external.selected, isTrue);
      expect(external.canRemove, isTrue);

      handle.calls.clear();
      await call<void>('selectSubtitleTrack', {'trackId': 3});
      expect(handle.calls, <String>['subtitle 3']);
      await call<void>('selectSubtitleTrack', {'trackId': trackId});
      expect(handle.calls.last, 'addSubtitle SRT BODY');

      await call<void>('removeSubtitleTrack', {'trackId': trackId});
      tracks = (await call<List<dynamic>>('tracks'))!
          .map((raw) => ErikaTrackInfo.fromMap(raw as Map))
          .toList();
      expect(tracks.where((t) => t.isExternal), isEmpty);
      expect(events.last.trackSelection.subtitle, isNull);
      await expectLater(
        call<void>('removeSubtitleTrack', {'trackId': 3}),
        throwsUnsupportedError,
      );
    });

    test(
      'a failing external subtitle leaves tracks and selection intact',
      () async {
        handle.addSubtitleError = StateError('bad script');
        await expectLater(
          call<int>('addExternalSubtitle', {
            'uri': 'https://example.test/x.ass',
          }),
          throwsStateError,
        );
        final tracks = (await call<List<dynamic>>('tracks'))!
            .map((raw) => ErikaTrackInfo.fromMap(raw as Map))
            .toList();
        expect(tracks.where((t) => t.isExternal), isEmpty);
        expect(events, isEmpty);
        // The previous embedded subtitle is selected again.
        expect(handle.calls.last, 'subtitle 3');
        expect(
          (await call<Map<String, Object?>>('invokeJson', {
            'method': 'trackSelection',
          }))!['value'],
          containsPair('subtitle', 3),
        );
      },
    );

    test('danmaku files and JSON load, replace and report tracks', () async {
      await call<void>('loadDanmakuJson', {'json': '[]'});
      final first = await call<int>('addDanmakuTrackFile', {
        'uri': 'https://example.test/d.xml',
        'name': 'bili',
        'offsetMicros': 0,
      });
      final second = await call<int>('addDanmakuTrackJson', {'json': '{}'});
      expect(<int?>[first, second], <int?>[2, 3]);
      final tracks = (await call<List<dynamic>>('danmakuTracks'))!
          .map((raw) => ErikaDanmakuTrackInfo.fromMap(raw as Map))
          .toList();
      expect(tracks.map((t) => t.itemCount), <int>[7, 7, 7]);
      expect(tracks[1].name, 'bili');
      await call<void>('clearDanmaku');
      expect(await call<List<dynamic>>('danmakuTracks'), isEmpty);
      await expectLater(
        call<int>('addDanmakuTrackJson', {
          'json': '{}',
          'offsetMicros': 500000,
        }),
        throwsUnsupportedError,
      );
      for (final method in <String>[
        'removeDanmakuTrack',
        'setDanmakuTrackEnabled',
        'setDanmakuTrackOffset',
      ]) {
        await expectLater(
          call<void>(method, {'trackId': 1}),
          throwsUnsupportedError,
          reason: method,
        );
      }
    });

    test('danmaku config maps onto configureDanmaku', () async {
      await call<void>('setDanmakuEnabled', {'enabled': false});
      await call<void>('setDanmakuConfig', {
        'fontSize': 28.0,
        'opacity': 0.5,
        'displayArea': 0.5,
        'scrollDurationSeconds': 8.0,
        'scrollSpeedFactor': 1.2,
        'mergeDuplicates': true,
        'blockTop': true,
        'blockWordsJson': '["spoiler","x"]',
        'outlineWidth': 2.0,
        'maxQuantity': 100,
      });
      await call<void>('setDanmakuGlobalOffset', {'offsetMicros': -1500000});
      expect(handle.danmakuConfigs, <Map<String, Object?>>[
        {'enabled': false},
        {
          'fontSize': 28.0,
          'opacity': 0.5,
          'area': 0.5,
          'duration': 8.0,
          'speed': 1.2,
          'mergeDuplicates': true,
          'blockTop': true,
          'blockWords': <String>['spoiler', 'x'],
        },
        {'delay': -1.5},
      ]);
    });

    test(
      'JSON method table: volume, subtitle delay, chapters, container',
      () async {
        Future<Map<String, Object?>> json(
          String method, [
          Map<String, Object?> arguments = const <String, Object?>{},
        ]) async => (await call<Map<String, Object?>>('invokeJson', {
          'method': method,
          'arguments': arguments,
        }))!;

        expect((await json('setMuted', {'muted': true}))['ok'], isTrue);
        expect((await json('volume'))['value'], {'volume': 1.0, 'muted': true});
        for (final layout in ErikaSubtitleLayout.values) {
          final reply = await json('setSubtitleLayout', {'layout': layout.nativeValue});
          expect(reply['ok'], isTrue);
          expect(handle.calls.last, 'subtitleLayout ${layout.name}');
        }
        expect((await json('setSubtitleLayout', {'layout': 9}))['ok'], isFalse);
        await json('setSubtitleDelay', {'delayMicros': -250000});
        expect(handle.delay, -0.25);
        expect((await json('subtitleDelay'))['value'], {
          'delayMicros': -250000,
        });
        expect((await json('trackSelection'))['value'], {
          'video': 0,
          'audio': 1,
          'subtitle': 3,
        });
        expect((await json('chapters'))['value'], {
          'chapters': [
            {'index': 0, 'title': 'Intro', 'startMs': 0, 'endMs': 5000},
            {'index': 1, 'title': 'Main', 'startMs': 5000},
          ],
        });
        expect((await json('container'))['value'], {
          'format': 'matroska',
          'bitRate': 4000000,
          'mediaOpen': true,
        });
        expect(
          (await json('sendDanmaku', {'text': 'hi', 'color': 0xFF0000}))['ok'],
          isTrue,
        );
        expect(handle.calls.last, 'sendDanmaku hi ff0000');
        expect(
          (await json('sendDanmaku', {'text': 'hi', 'mode': 'top'}))['ok'],
          isFalse,
        );
        expect((await json('setOpenStartPosition'))['ok'], isFalse);
        final unknown = await json('subtitleText');
        expect(unknown['ok'], isFalse);
        expect(unknown['code'], 'unknown_method');
        final bad = await json('setSubtitleDelay');
        expect(bad['ok'], isFalse);
        expect(bad['error'], contains('Invalid arguments'));
        expect((await json('setMuted', {'muted': 'yes'}))['ok'], isFalse);
      },
    );

    test('upscaler maps modes, status and custom models', () async {
      await call<void>('setUpscaler', {
        'mode': ErikaUpscalerMode.artCnnC4F16Ds.nativeValue,
      });
      await call<void>('loadUpscalerModel', {
        'name': 'm',
        'data': Uint8List(4),
      });
      await call<void>('clearUpscalerModel');
      expect(handle.calls, <String>[
        'upscaler artcnn_c4f16_ds',
        'model m 4',
        'clearModel',
      ]);
      final status = ErikaUpscalerStatus.fromMap(
        (await call<Map<dynamic, dynamic>>('getUpscalerStatus'))!,
      );
      expect(status.requestedMode, ErikaUpscalerMode.fsr1);
      expect(status.activeBackend, ErikaUpscalerBackendStatus.scalar);
      expect(status.upscaledFrames, 30);
      for (final mode in <ErikaUpscalerMode>[
        ErikaUpscalerMode.metalFxSpatial,
        ErikaUpscalerMode.platformVideo,
        ErikaUpscalerMode.artCnnR8F64,
      ]) {
        await expectLater(
          call<void>('setUpscaler', {'mode': mode.nativeValue}),
          throwsUnsupportedError,
          reason: '$mode',
        );
      }
    });

    test('screenshot returns the capture bytes', () async {
      final bytes = await call<Uint8List>('screenshot', {'width': 640});
      expect(bytes, <int>[0x89, 0x50]);
      expect(handle.calls.last, 'capture 640');
    });
  });

  test('native-only features fail loudly', () async {
    for (final method in <String>[
      'getOutputStatus',
      'getResourceStatus',
      'getPresenterStats',
      'getDiagnosticsSnapshot',
      'getLogs',
      'setDebugHudEnabled',
      'registerSubtitleMemoryFont',
      'setSubtitleStyle',
      'createTexture',
      'attachOverlay',
      'graphicsAdapters',
    ]) {
      await expectLater(
        call<Object?>(method),
        throwsUnsupportedError,
        reason: method,
      );
    }
  });

  test('view attachment is an accepted no-op', () async {
    await call<void>('attachView', {'viewId': 1});
    await call<void>('detachView', {'viewId': 1});
    await call<void>('detachOverlay');
    expect(handle.calls, isEmpty);
  });

  test('media session configuration and textures are unsupported', () async {
    for (final method in <String>[
      'setMediaMetadata',
      'setSystemMediaNavigation',
    ]) {
      await expectLater(call<void>(method), throwsUnsupportedError);
    }
    // Texture calls carry no playerId.
    for (final method in <String>[
      'createTexture',
      'resizeTexture',
      'releaseTexture',
    ]) {
      await expectLater(
        backend.invokeMethod<int>(method, <String, Object?>{
          'width': 1,
          'height': 1,
          'scale': 1.0,
        }),
        throwsUnsupportedError,
        reason: method,
      );
    }
  });

  test('open rejects HTTP cache tuning instead of ignoring it', () async {
    for (final key in <String>['httpReadAheadBytes', 'httpBackBufferBytes']) {
      await expectLater(
        backend.invokeMethod<void>('open', <String, Object?>{
          'playerId': id,
          'uri': 'a.mp4',
          key: 1024,
        }),
        throwsUnsupportedError,
        reason: key,
      );
    }
    expect(handle.calls, isEmpty);
  });

  test('open rejects an HTTP proxy', () async {
    await expectLater(
      backend.invokeMethod<void>('open', <String, Object?>{
        'playerId': id,
        'uri': 'a.mp4',
        'httpProxy': 'http://127.0.0.1:7890',
      }),
      throwsUnsupportedError,
    );
    expect(handle.calls, isEmpty);
  });

  test('dispose destroys the player and forgets the id', () async {
    await call<void>('dispose');
    await pumpEventQueue();
    expect(handle.destroyed, isTrue);
    expect(backend.canvasOf(id), isNull);
    await expectLater(call<void>('play'), throwsStateError);
    // Disposing twice is harmless.
    await call<void>('dispose');
  });

  test('ErikaWebOptions pins the runtime to the package version', () {
    expect(
      ErikaWebOptions.defaultRuntimeUrl,
      'https://cdn.jsdelivr.net/npm/@aimessoft/liberika-web@'
      '${ErikaWebOptions.runtimeVersion}/index.js',
    );
  });
}
