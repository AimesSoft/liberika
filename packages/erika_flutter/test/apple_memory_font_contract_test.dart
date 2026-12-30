import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

void main() {
  for (final platform in <String>['ios', 'tvos']) {
    test('$platform exposes and force-links subtitle memory fonts', () {
      final plugin = File(
        '$platform/Classes/ErikaFlutterPlugin.swift',
      ).readAsStringSync();
      final podspec = File(
        '$platform/erika_flutter.podspec',
      ).readAsStringSync();

      for (final method in <String>[
        'registerSubtitleMemoryFont',
        'selectSubtitleMemoryFonts',
        'clearSubtitleMemoryFonts',
        'getSubtitleMemoryFontStatus',
      ]) {
        expect(plugin, contains('case "$method"'));
      }

      for (final symbol in <String>[
        'erika_presenter_register_subtitle_memory_font',
        'erika_presenter_select_subtitle_memory_fonts',
        'erika_presenter_clear_subtitle_memory_fonts',
        'erika_presenter_get_subtitle_memory_font_status',
        'erika_subtitle_memory_font_status_free',
      ]) {
        expect(plugin, contains('"$symbol"'));
        expect(podspec, contains(symbol));
      }
    });
  }

  test('tvOS exposes Now Playing metadata and remote commands', () {
    final plugin = File(
      'tvos/Classes/ErikaFlutterPlugin.swift',
    ).readAsStringSync();
    final podspec = File(
      'tvos/erika_flutter.podspec',
    ).readAsStringSync();

    expect(plugin, contains('import MediaPlayer'));
    expect(plugin, contains('MPNowPlayingInfoCenter.default()'));
    expect(plugin, contains('MPRemoteCommandCenter.shared()'));
    expect(plugin, contains('case "setMediaMetadata"'));
    expect(plugin, contains('case "setSystemMediaNavigation"'));
    expect(podspec, contains('-framework MediaPlayer'));
  });

  test('release builds complete Apple XCFrameworks', () {
    final workflowFile = File('../../.github/workflows/release.yml');
    if (!workflowFile.existsSync()) {
      return;
    }
    final workflow = workflowFile.readAsStringSync();

    for (final target in <String>[
      'aarch64-apple-tvos',
      'aarch64-apple-tvos-sim',
      'x86_64-apple-tvos',
    ]) {
      expect(workflow, contains(target));
    }
    expect(workflow, contains('dist/erika-capi-tvos.zip'));
  });
}
