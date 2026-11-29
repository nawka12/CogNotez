import 'dart:async';

import 'package:flutter/material.dart';
import 'package:provider/provider.dart';
import 'package:flutter_localizations/flutter_localizations.dart';
import 'l10n/app_localizations.dart';
import 'screens/home_screen.dart';
import 'screens/splash_screen.dart';
import 'services/theme_service.dart';
import 'services/database_service.dart';
import 'services/notes_service.dart';
import 'services/media_storage_service.dart';
import 'services/sync_service.dart';
import 'database/database_helper.dart';
import 'services/template_service.dart';
import 'services/settings_service.dart';
import 'utils/app_theme.dart';

// Global services initialized before app start
late DatabaseService _databaseService;
late TemplateService _templateService;
late SettingsService _settingsService;
late NotesService _notesService;
late SyncService _syncService;

void main() async {
  WidgetsFlutterBinding.ensureInitialized();

  // Initialize minimal services for splash screen
  _databaseService = DatabaseService();
  _templateService = TemplateService();
  _settingsService = SettingsService();
  _notesService = NotesService(_databaseService);
  _syncService = SyncService(
    db: DatabaseHelper.instance,
    mediaDir: () => MediaStorageService().mediaDirectory,
    reloadNotes: () async {
      await _notesService.loadNotes();
      await _notesService.loadTags();
    },
  );
  _notesService.onLocalChange = _syncService.noteChanged;

  // Pre-load settings for theme/language (quick operation)
  await _settingsService.loadSettings();

  runApp(
    MultiProvider(
      providers: [
        ChangeNotifierProvider(create: (_) => ThemeService()),
        ChangeNotifierProvider.value(value: _notesService),
        ChangeNotifierProvider.value(value: _syncService),
        ChangeNotifierProvider.value(value: _templateService),
        Provider.value(value: _databaseService),
        ChangeNotifierProvider.value(value: _settingsService),
      ],
      child: const CogNotezApp(),
    ),
  );
}

class CogNotezApp extends StatefulWidget {
  const CogNotezApp({super.key});

  @override
  State<CogNotezApp> createState() => _CogNotezAppState();
}

class _CogNotezAppState extends State<CogNotezApp> with WidgetsBindingObserver {
  bool _isInitialized = false;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) => _syncService.lifecycle(state);

  Future<void> _initialize() async {
    // Initialize database
    await _databaseService.initialize();

    // Initialize template service
    await _templateService.initialize();

    // Load notes
    final notesService = Provider.of<NotesService>(context, listen: false);
    await notesService.loadNotes();
    await notesService.loadTags();

    // Sync starts in the background: a slow sign-in must not hold up the splash screen.
    unawaited(_syncService.init());
  }

  void _onSplashComplete() {
    setState(() {
      _isInitialized = true;
    });
  }

  @override
  Widget build(BuildContext context) {
    return Consumer2<ThemeService, SettingsService>(
      builder: (context, themeService, settingsService, _) {
        final locale = Locale(settingsService.settings.language);
        return MaterialApp(
          title: 'CogNotez',
          debugShowCheckedModeBanner: false,
          theme: AppTheme.lightTheme,
          darkTheme: AppTheme.darkTheme,
          themeMode: themeService.themeMode,
          localizationsDelegates: [
            AppLocalizations.delegate,
            GlobalMaterialLocalizations.delegate,
            GlobalWidgetsLocalizations.delegate,
            GlobalCupertinoLocalizations.delegate,
          ],
          supportedLocales: const [
            Locale('en', ''),
            Locale('es', ''),
            Locale('id', ''),
            Locale('ja', ''),
            Locale('jv', ''),
          ],
          locale: locale,
          home: _isInitialized
              ? const HomeScreen()
              : SplashScreen(
                  onInitialize: _initialize,
                  onComplete: _onSplashComplete,
                ),
          // Add responsive scaling for mobile devices
          builder: (context, child) {
            final mediaQueryData = MediaQuery.of(context);
            final scale = mediaQueryData.size.width < 600 ? 0.9 : 1.0;

            return MediaQuery(
              data: mediaQueryData.copyWith(textScaleFactor: scale),
              child: child!,
            );
          },
        );
      },
    );
  }
}

