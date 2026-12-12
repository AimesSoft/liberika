import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

void main() {
  test('Windows accepts both StandardMessageCodec integer widths', () {
    final plugin = File(
      'windows/erika_flutter_plugin.cpp',
    ).readAsStringSync();
    final parseStart = plugin.indexOf('uint64_t OpenByteCountArg(');
    final parseEnd =
        plugin.indexOf('std::optional<int64_t> Int64Value(', parseStart);

    expect(parseStart, greaterThanOrEqualTo(0));
    expect(parseEnd, greaterThan(parseStart));
    final parser = plugin.substring(parseStart, parseEnd);
    expect(parser, contains('std::get_if<int32_t>'));
    expect(parser, contains('std::get_if<int64_t>'));
    expect(parser, contains('*value < 0'));

    // Both HTTP byte-count arguments share the one validated parser.
    for (final name in <String>['httpReadAheadBytes', 'httpBackBufferBytes']) {
      expect(plugin, contains('OpenByteCountArg(args, "$name")'));
    }
  });

  for (final platform in <String>['ios', 'macos', 'tvos']) {
    test('$platform validates read-ahead before converting to UInt64', () {
      final plugin = File(
        '$platform/Classes/ErikaFlutterPlugin.swift',
      ).readAsStringSync();

      expect(
        plugin,
        contains(
          'let readAhead = try optionalReadAheadBytes('
          'args["httpReadAheadBytes"])',
        ),
      );
      expect(plugin, contains('numericValue >= 0'));
      expect(plugin,
          contains('numericValue.rounded(.towardZero) == numericValue'));
    });

    test('$platform validates the rewind budget through the same helper', () {
      final plugin = File(
        '$platform/Classes/ErikaFlutterPlugin.swift',
      ).readAsStringSync();

      expect(
        plugin,
        contains(
          'let backBuffer = try optionalBackBufferBytes('
          'args["httpBackBufferBytes"])',
        ),
      );
      expect(
        plugin,
        contains(
          'try optionalByteCount(value, name: "httpBackBufferBytes")',
        ),
      );
    });
  }

  test('Windows forwards httpProxy to every ErikaOpenOptions it builds', () {
    final plugin = File(
      'windows/erika_flutter_plugin.cpp',
    ).readAsStringSync();

    expect(plugin, contains('std::string OpenHttpProxy('));
    expect(plugin, contains('OpenHttpProxy(args)'));
    // Validation, the open itself, and the argument pre-check all read it.
    expect(
      RegExp(r'options\.http_proxy = http_proxy\.empty\(\)')
          .allMatches(plugin)
          .length,
      2,
    );
    // An old native library must refuse the proxy instead of dropping it.
    expect(
        plugin, contains('httpBackBufferBytes / httpProxy cannot be applied'));
  });

  for (final platform in <String>['ios', 'macos', 'tvos']) {
    test('$platform passes httpProxy through the C open options', () {
      final plugin = File(
        '$platform/Classes/ErikaFlutterPlugin.swift',
      ).readAsStringSync();

      // The proxy took the last reserved slot of the C struct.
      expect(plugin, contains('var httpProxy: UnsafePointer<CChar>? = nil'));
      expect(plugin, isNot(contains('var reserved: UInt64 = 0')));
      expect(plugin, contains('args["httpProxy"] as? String'));
      expect(plugin, contains('httpProxy.utf8.contains(0)'));
      expect(plugin, contains('withOptionalProxyCString(httpProxy)'));
      expect(plugin, contains('!httpProxy.isEmpty'));
    });
  }

  test('the erika.h copies agree on the proxy slot', () {
    // The package's own copy is always present; the monorepo copies are
    // compared when the package is tested inside the repository.
    final headers = <String>[
      'native/include/erika.h',
      '../../crates/erika_capi/include/erika.h',
      '../erika_ohos/src/main/cpp/include/erika.h',
    ]
        .map(File.new)
        .where((File file) => file.existsSync())
        .map((File file) => file.readAsStringSync())
        .toList();

    expect(headers, isNotEmpty);
    for (final header in headers) {
      expect(header, contains('const char *http_proxy;\n#if UINTPTR_MAX'));
      expect(header, contains('uint32_t http_proxy_padding;'));
      expect(header,
          isNot(contains('uint64_t reserved[1];\n} ErikaOpenOptions;')));
    }
    for (final header in headers.skip(1)) {
      expect(header, headers.first);
    }
  });

  test('the Windows and Linux plugins need no per-platform proxy plumbing', () {
    // Linux and Android hand the Dart arguments to the JSON bridge unchanged.
    final linux = File('linux/erika_flutter_plugin.cc').readAsStringSync();
    expect(linux, contains('erika_presenter_open_json_cancellable'));
    expect(linux, contains('fl_message_codec_encode_message'));
    final android = File(
      'android/src/main/kotlin/dev/aimesoft/erika_flutter/NativeJson.kt',
    ).readAsStringSync();
    expect(android, contains('arguments.forEach'));
  });
}
