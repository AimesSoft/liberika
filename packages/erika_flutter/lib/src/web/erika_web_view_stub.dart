import 'package:flutter/widgets.dart';

import '../erika_player.dart';

/// Native platforms never build the Web view.
Widget buildErikaWebVideoView({
  required ErikaPlayer player,
  ValueChanged<int?>? onPlatformViewIdChanged,
}) =>
    const SizedBox.shrink();
