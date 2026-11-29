// Port of desktop-v5/tests/hlc.test.ts (the store-backed case is desktop-only and left out).
import 'package:flutter_test/flutter_test.dart';

import 'package:cognotez/sync/hlc.dart';

final RegExp _format = RegExp(r'^\d{13}-[0-9a-z]{4}-dev$');

void main() {
  test('formats revs as ms(13)-counter(base36,4)-device', () {
    final h = Hlc('dev', () => 1700000000000);
    expect(h.now(), '1700000000000-0000-dev');
    expect(h.now(), '1700000000000-0001-dev'); // same ms -> counter
    final p = parseRev('1700000000000-00zz-a-b')!;
    expect(p.ms, 1700000000000);
    expect(p.counter, 35 * 36 + 35);
    expect(p.deviceId, 'a-b');
    expect(parseRev('nope'), isNull);
  });

  test('is strictly monotonic with a frozen clock', () {
    final h = Hlc('dev', () => 5000000000000);
    final revs = List.generate(2000, (_) => h.now());
    for (var i = 1; i < revs.length; i++) {
      expect(revs[i].compareTo(revs[i - 1]) > 0, isTrue);
    }
    expect(revs.every(_format.hasMatch), isTrue);
  });

  test('stays monotonic when the wall clock goes backwards', () {
    var t = 1700000005000;
    final h = Hlc('dev', () => t);
    final a = h.now();
    t = 1700000000000; // clock jumps back 5s
    final b = h.now();
    final c = h.now();
    t = 1700000010000; // and recovers
    final d = h.now();
    final all = [a, b, c, d];
    for (var i = 1; i < all.length; i++) {
      expect(all[i].compareTo(all[i - 1]) > 0, isTrue);
    }
    expect(parseRev(b)!.ms, 1700000005000); // physical part never regresses
  });

  test('receive() merges a remote rev and returns something newer than both', () {
    var t = 1700000000000;
    final h = Hlc('dev', () => t);
    final local = h.now();
    const remote = '1700000009000-0003-other';
    final merged = h.receive(remote);
    expect(merged.compareTo(remote) > 0, isTrue);
    expect(merged.compareTo(local) > 0, isTrue);
    expect(h.now().compareTo(merged) > 0, isTrue);
    // an older remote rev doesn't move us backwards
    final after = h.receive('1600000000000-0000-other');
    expect(after.compareTo(merged) > 0, isTrue);
    // wall clock ahead of everything wins and resets the counter
    t = 1700000100000;
    expect(h.receive(remote), '1700000100000-0000-dev');
    expect(() => h.receive('garbage'), throwsFormatException);
  });

  test('rolls into the next ms instead of overflowing the 4-char counter', () {
    final h = Hlc('dev', () => 1700000000000);
    var prev = h.now();
    var ok = true;
    for (var i = 0; i < 36 * 36 * 36 * 36 + 5; i++) {
      final r = h.now();
      ok = ok && r.compareTo(prev) > 0 && _format.hasMatch(r);
      prev = r;
    }
    expect(ok, isTrue);
    expect(parseRev(prev)!.ms, greaterThan(1700000000000)); // spilled into the next ms
  });

  test('caps how far another device’s rev can pull the clock ahead (drift cap)', () {
    const t = 1700000000000;
    final h = Hlc('dev', () => t);
    const far = '${t + 10 * 365 * 86400000}-0005-other';
    final r = h.receive(far);
    expect(parseRev(r)!.ms, t + maxDriftMs);
    expect(r.compareTo(far) < 0, isTrue); // allowed: rev order only decides determinism and the merge's "b" side
    expect(parseRev(h.receive('${t + 10 * 365 * 86400000}-0005-other~0123abcd'))!.ms, t + maxDriftMs); // merge revs too
    // Within the cap, a remote rev counts in full.
    const near = '${t + maxDriftMs - 1}-0007-other';
    expect(h.receive(near).compareTo(near) > 0, isTrue);
    // This device's own revs always count in full, so its revs stay unique.
    const own = '${t + 10 * 365 * 86400000}-0003-dev';
    expect(h.receive(own).compareTo(own) > 0, isTrue);
    expect(h.now().compareTo(own) > 0, isTrue);
  });

  test('never reads the wall clock past maxMs, so edit revs keep 13 digits below 9e12', () {
    final h = Hlc('dev', () => 99999999999999);
    expect(parseRev(h.now())!.ms, maxMs);
    expect(parseRev(h.receive('$maxMs-0001-dev'))!.ms, maxMs);
    expect(h.now(), matches(RegExp(r'^8999999999999-[0-9a-z]{4}-dev$')));
  });
}
