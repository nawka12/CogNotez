// Port of the LIMITS subset and tag rules used by sync (desktop-v5/src/main/guards.ts). Only what sync needs.

abstract final class Limits {
  static const int title = 1000;
  static const int body = 5000000;
  static const int tag = 100;
  static const int tags = 50;
}

final RegExp _controlRe = RegExp(r'[\u0000-\u001f\u007f]');

/// The local tag rules, with the tag already trimmed: non-empty, no control characters, no leading or trailing
/// slash, no "//". Mirrors the inline check in sync/format.ts.
bool isValidTagName(String s) {
  return s.isNotEmpty &&
      s == s.trim() &&
      !_controlRe.hasMatch(s) &&
      !s.startsWith('/') &&
      !s.endsWith('/') &&
      !s.contains('//');
}
