// Hybrid logical clock. Rev format: `${ms(13)}-${counter(base36, 4)}-${deviceId}`.
// Plain string comparison orders revs by (ms, counter, deviceId). See docs/v5/sync-v2.md §2.
// Port of desktop-v5/src/main/hlc.ts.

final RegExp _revRe = RegExp(r'^(\d{13})-([0-9a-z]{4})-(.+)$');
const int counterMax = 36 * 36 * 36 * 36 - 1;

/// Edit revs stay below 9 000 000 000 000 ms (year 2255), so merge-rev carries can never need a 14th digit.
const int maxMs = 8999999999999;

/// How far ahead of the wall clock another device's rev may pull this clock.
const int maxDriftMs = 24 * 60 * 60000;

class ParsedRev {
  const ParsedRev({required this.ms, required this.counter, required this.deviceId});

  final int ms;
  final int counter;
  final String deviceId;
}

ParsedRev? parseRev(String rev) {
  final m = _revRe.firstMatch(rev);
  if (m == null) return null;
  return ParsedRev(ms: int.parse(m.group(1)!), counter: int.parse(m.group(2)!, radix: 36), deviceId: m.group(3)!);
}

class Hlc {
  /// [wall] is injectable so tests can drive the clock backwards.
  Hlc(this.deviceId, [int Function()? wall])
      : _wall = wall ?? (() => DateTime.now().millisecondsSinceEpoch);

  final String deviceId;
  final int Function() _wall;
  int _ms = 0;
  int _counter = 0;

  /// A new rev for a local event. Strictly greater than any rev returned or received before.
  String now() {
    final wallNow = _wall();
    final w = wallNow < maxMs ? wallNow : maxMs;
    if (w > _ms) {
      _ms = w;
      _counter = 0;
    } else {
      _counter++;
    }
    return _stamp();
  }

  /// Merge a remote rev (sync) and return a rev greater than everything local and than the remote rev, unless that
  /// rev is from another device and more than [maxDriftMs] ahead of the wall clock: then it counts as wall +
  /// [maxDriftMs]. This device's own revs always count in full, so its revs stay unique.
  String receive(String remoteRev) {
    final r = parseRev(remoteRev);
    if (r == null) throw const FormatException('invalid rev');
    final wallNow = _wall();
    final w = wallNow < maxMs ? wallNow : maxMs;
    final cap = r.deviceId == deviceId ? maxMs : (w + maxDriftMs < maxMs ? w + maxDriftMs : maxMs);
    var remoteMs = r.ms;
    var remoteCounter = r.counter;
    if (remoteMs > cap) {
      remoteMs = cap;
      remoteCounter = 0;
    }
    final ms = [_ms, remoteMs, w].reduce((a, b) => a > b ? a : b);
    var counter = 0;
    if (ms == _ms && ms == remoteMs) {
      counter = (_counter > remoteCounter ? _counter : remoteCounter) + 1;
    } else if (ms == _ms) {
      counter = _counter + 1;
    } else if (ms == remoteMs) {
      counter = remoteCounter + 1;
    }
    _ms = ms;
    _counter = counter;
    return _stamp();
  }

  String _stamp() {
    if (_counter > counterMax) {
      _ms++;
      _counter = 0;
    }
    return '${_ms.toString().padLeft(13, '0')}-${_counter.toRadixString(36).padLeft(4, '0')}-$deviceId';
  }
}
