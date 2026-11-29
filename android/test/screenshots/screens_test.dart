// Renders the Sync v2 screens to PNGs on the host, so they can be reviewed without a device. Runs only when
// SCREENSHOTS_DIR is set:  SCREENSHOTS_DIR=/some/dir flutter test test/screenshots
// Real fonts (Roboto and MaterialIcons from the Flutter SDK), a phone-sized surface (1080x2400 at 2.625), light and dark.
import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:cognotez/l10n/app_localizations.dart';
import 'package:cognotez/models/note.dart';
import 'package:cognotez/screens/home_screen.dart';
import 'package:cognotez/screens/note_editor_screen.dart';
import 'package:cognotez/screens/settings_screen.dart';
import 'package:cognotez/screens/trash_screen.dart';
import 'package:cognotez/services/database_service.dart';
import 'package:cognotez/services/notes_service.dart';
import 'package:cognotez/services/settings_service.dart';
import 'package:cognotez/services/template_service.dart';
import 'package:cognotez/services/theme_service.dart';
import 'package:cognotez/utils/app_theme.dart';
import 'package:cognotez/widgets/sync_passphrase_dialog.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_localizations/flutter_localizations.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../data/helpers.dart';
import '../engine/harness.dart' show useSyncTestEnv;
import '../service/sync_service_test.dart' show Phone;
import '../support/memory_transport.dart';

final shotsDir = Platform.environment['SCREENSHOTS_DIR'];

/// The SDK that runs this test: FLUTTER_ROOT, else the `flutter` on PATH, else the one that started the test.
String flutterRoot() {
  final env = Platform.environment['FLUTTER_ROOT'];
  if (env != null && Directory('$env/bin/cache').existsSync()) return env;
  final sep = Platform.isWindows ? ';' : ':';
  for (final dir in (Platform.environment['PATH'] ?? '').split(sep)) {
    final f = File('$dir/flutter');
    if (f.existsSync()) return File(f.resolveSymbolicLinksSync()).parent.parent.path;
  }
  // .../bin/cache/artifacts/engine/<platform>/flutter_tester
  return File(Platform.resolvedExecutable).parent.parent.parent.parent.parent.parent.path;
}

Future<void> loadFonts() async {
  final dir = '${flutterRoot()}/bin/cache/artifacts/material_fonts';
  Future<void> family(String name, List<String> files) {
    final loader = FontLoader(name);
    for (final f in files) {
      loader.addFont(File('$dir/$f').readAsBytes().then((b) => ByteData.sublistView(b)));
    }
    return loader.load();
  }

  await family('Roboto', [
    for (final w in ['Light', 'Regular', 'Medium', 'Bold', 'Italic']) 'Roboto-$w.ttf',
  ]);
  await family('MaterialIcons', ['MaterialIcons-Regular.otf']);
}

final boundary = GlobalKey();
late ThemeService themes;
late NotesService notesService;
late Phone phone;

/// Real DB and sync work needs real time; the widget tester's clock does not run it.
Future<void> settle(WidgetTester t) async {
  for (var i = 0; i < 4; i++) {
    await t.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 60)));
    await t.pump(const Duration(milliseconds: 60));
  }
}

DateTime ago(Duration d) => DateTime.now().subtract(d);

Note mk(String id, String title, String body,
        {Duration age = const Duration(hours: 3), String? conflictOf, bool pinned = false, List<String> tags = const []}) =>
    Note(
        id: id,
        title: title,
        content: body,
        createdAt: ago(age + const Duration(days: 2)),
        updatedAt: ago(age),
        conflictOf: conflictOf,
        isPinned: pinned,
        tags: tags,
        wordCount: body.split(RegExp(r'\s+')).length);

const meetingBody = '''# Planning meeting

Decisions from Tuesday:

- Ship the sync settings this week
- Keep **both** versions when two devices edit the same note
- Review the trash wording with the desktop app

Next steps: write the release notes and tag the build.''';

/// One "phone" with a database, a sync service and the notes service the screens read.
Future<void> world(WidgetTester t, {bool syncOn = false, int Function()? wall}) async {
  useSyncTestEnv();
  FlutterSecureStorage.setMockInitialValues({});
  SharedPreferences.setMockInitialValues({});
  final env = Env();
  phone = Phone(MemoryRemote(), env: env, helper: env.helper(wall: wall));
  await t.runAsync(() async {
    await phone.sync.init();
    if (syncOn) {
      phone.now = DateTime(2026, 11, 29, 14, 32).millisecondsSinceEpoch;
      await phone.sync.enable();
      await phone.settle();
    }
    notesService = NotesService(DatabaseService(phone.db));
    themes = ThemeService();
    await themes.setThemeMode(ThemeMode.light);
  });
}

/// A phone falls back to Roboto for a style without a family; the test engine falls back to a box font, so the
/// app bar title (whose style has none) gets it explicitly.
ThemeData withRoboto(ThemeData t) => t.copyWith(
    appBarTheme: t.appBarTheme.copyWith(titleTextStyle: t.appBarTheme.titleTextStyle?.copyWith(fontFamily: 'Roboto')));

Future<void> pumpApp(WidgetTester t, Widget home) async {
  t.view.physicalSize = const Size(1080, 2400);
  t.view.devicePixelRatio = 2.625;
  addTearDown(t.view.reset);
  await t.runAsync(() async {
    await notesService.loadNotes();
    await notesService.loadTags();
  });
  await t.pumpWidget(RepaintBoundary(
    key: boundary,
    child: MultiProvider(
      providers: [
        ChangeNotifierProvider.value(value: themes),
        ChangeNotifierProvider.value(value: notesService),
        ChangeNotifierProvider.value(value: phone.sync),
        ChangeNotifierProvider(create: (_) => TemplateService()),
        Provider.value(value: DatabaseService(phone.db)),
        ChangeNotifierProvider(create: (_) => SettingsService()),
      ],
      child: Consumer<ThemeService>(
        builder: (context, theme, _) => MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: withRoboto(AppTheme.lightTheme),
          darkTheme: withRoboto(AppTheme.darkTheme),
          themeMode: theme.themeMode,
          localizationsDelegates: const [
            AppLocalizations.delegate,
            GlobalMaterialLocalizations.delegate,
            GlobalWidgetsLocalizations.delegate,
            GlobalCupertinoLocalizations.delegate,
          ],
          supportedLocales: const [Locale('en', '')],
          locale: const Locale('en'),
          // same text scale as main.dart
          builder: (context, child) => MediaQuery(
            data: MediaQuery.of(context).copyWith(textScaler: const TextScaler.linear(0.9)),
            child: child!,
          ),
          home: home,
        ),
      ),
    ),
  ));
  await settle(t);
}

Future<void> capture(WidgetTester t, String name, ThemeMode mode) async {
  await t.runAsync(() => themes.setThemeMode(mode));
  // the theme fades, and buttons fade after it
  for (var i = 0; i < 3; i++) {
    await t.pump(const Duration(milliseconds: 500));
  }
  await settle(t);
  await t.runAsync(() async {
    final b = boundary.currentContext!.findRenderObject() as RenderRepaintBoundary;
    final image = await b.toImage(pixelRatio: t.view.devicePixelRatio);
    final png = await image.toByteData(format: ui.ImageByteFormat.png);
    final file = File('$shotsDir/${name}_${mode == ThemeMode.dark ? 'dark' : 'light'}.png');
    file.parent.createSync(recursive: true);
    file.writeAsBytesSync(png!.buffer.asUint8List());
  });
}

Future<void> both(WidgetTester t, String name) async {
  await capture(t, name, ThemeMode.light);
  await capture(t, name, ThemeMode.dark);
}

void main() {
  final skip = shotsDir == null; // set SCREENSHOTS_DIR to render

  setUpAll(() async {
    TestWidgetsFlutterBinding.ensureInitialized();
    if (shotsDir != null) await loadFonts();
  });

  testWidgets('settings, sync off', (t) async {
    await world(t);
    await pumpApp(t, const SettingsScreen(showSync: true));
    await both(t, 'settings_sync_off');
  }, skip: skip);

  testWidgets('settings, sync on with 2 conflicts', (t) async {
    await world(t, syncOn: true);
    await t.runAsync(() async {
      await phone.db.insertNote(mk('note-0001-aaaa', 'Planning meeting', meetingBody));
      for (final i in [2, 3]) {
        await phone.db.insertNote(mk('note-000$i-copy', 'Planning meeting', meetingBody, conflictOf: 'note-0001-aaaa'));
      }
      await phone.sync.refresh();
    });
    expect(phone.sync.conflicts, 2);
    await pumpApp(t, const SettingsScreen(showSync: true));
    await both(t, 'settings_sync_on');
  }, skip: skip);

  testWidgets('passphrase dialog (create)', (t) async {
    await world(t);
    await pumpApp(t, const SettingsScreen(showSync: true));
    unawaited(showDialog<void>(
      context: t.element(find.byType(SettingsScreen)),
      builder: (_) => SyncPassphraseDialog(create: true, onSubmit: (_) async => null),
    ));
    await t.pump(const Duration(milliseconds: 400));
    final inDialog = find.byType(AlertDialog);
    await t.tap(find.descendant(of: inDialog, matching: find.byType(Switch)));
    await t.pump(const Duration(milliseconds: 300));
    final fields = find.descendant(of: inDialog, matching: find.byType(TextField));
    await t.enterText(fields.first, 'correct horse battery');
    await t.enterText(fields.last, 'correct horse battery');
    await t.pump(const Duration(milliseconds: 300));
    await both(t, 'passphrase_dialog');
  }, skip: skip);

  testWidgets('trash list with 3 notes', (t) async {
    var clock = DateTime.now().subtract(const Duration(days: 4)).millisecondsSinceEpoch;
    await world(t, wall: () => clock);
    await t.runAsync(() async {
      final trashed = [
        (mk('note-0001-aaaa', 'Grocery list', 'Oat milk, coffee beans, lemons, rice'), const Duration(days: 3)),
        (mk('note-0002-aaaa', 'Old project ideas', '# Ideas\n\nA small app that syncs notes between phone and desktop'), const Duration(days: 1)),
        (mk('note-0003-aaaa', 'Draft: release notes', 'Sync v2 is here: trash, conflicted copies and locked notes that sync.'), const Duration(hours: 2)),
      ];
      await phone.db.insertNote(mk('note-0009-keep', 'A note that stays', 'Not in the trash'));
      for (final (n, deletedAgo) in trashed) {
        await phone.db.insertNote(n);
        clock = ago(deletedAgo).millisecondsSinceEpoch;
        await notesService.deleteNote(n.id);
      }
    });
    await pumpApp(t, const TrashScreen());
    await both(t, 'trash_list');
  }, skip: skip);

  testWidgets('editor with the conflict banner', (t) async {
    await world(t, syncOn: true);
    final copy = mk('note-0002-copy', 'Planning meeting', meetingBody.replaceFirst('this week', 'next week'), conflictOf: 'note-0001-aaaa');
    await t.runAsync(() async {
      await phone.db.insertNote(mk('note-0001-aaaa', 'Planning meeting', meetingBody));
      await phone.db.insertNote(copy);
    });
    await pumpApp(t, NoteEditorScreen(note: copy, isNew: false));
    await both(t, 'editor_conflict_banner');
  }, skip: skip);

  testWidgets('editor with the trash banner', (t) async {
    await world(t);
    await t.runAsync(() async {
      await phone.db.insertNote(mk('note-0001-aaaa', 'Old project ideas', meetingBody));
      await notesService.deleteNote('note-0001-aaaa');
    });
    final trashed = (await t.runAsync(() => phone.db.getNoteById('note-0001-aaaa')))!;
    await pumpApp(t, NoteEditorScreen(note: trashed, isNew: false));
    await both(t, 'editor_trash_banner');
  }, skip: skip);

  testWidgets('home with the sync status icon', (t) async {
    await world(t, syncOn: true);
    await t.runAsync(() async {
      await phone.db.insertNote(mk('note-0001-aaaa', 'Planning meeting', meetingBody, age: const Duration(hours: 5), pinned: true));
      await phone.db.insertNote(mk('note-0002-copy', 'Planning meeting', meetingBody.replaceFirst('this week', 'next week'),
          age: const Duration(minutes: 20), conflictOf: 'note-0001-aaaa'));
      await phone.db.insertNote(mk('note-0003-aaaa', 'Grocery list', 'Oat milk, coffee beans, lemons, rice', age: const Duration(days: 1)));
      await phone.db.insertNote(mk('note-0004-aaaa', 'Reading list', 'The Mythical Man-Month, A Philosophy of Software Design', age: const Duration(days: 4)));
      await phone.db.insertNote(mk('note-0005-aaaa', 'Old ideas', 'Not needed any more'));
      await notesService.deleteNote('note-0005-aaaa');
    });
    await pumpApp(t, const HomeScreen());
    await both(t, 'home_sync_icon');

    // the sidebar with its Trash entry and count
    final scaffold = t.firstState<ScaffoldState>(find.byType(Scaffold).first);
    scaffold.openDrawer();
    await t.pump(const Duration(milliseconds: 500));
    await both(t, 'home_sidebar_trash');
  }, skip: skip);
}
