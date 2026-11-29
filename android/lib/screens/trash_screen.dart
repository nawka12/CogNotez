import 'package:flutter/material.dart';
import 'package:provider/provider.dart';
import '../l10n/app_localizations.dart';
import '../models/note.dart';
import '../services/notes_service.dart';
import '../utils/app_theme.dart';
import '../utils/date_formatter.dart';
import '../widgets/password_dialog.dart';
import '../widgets/styled_dialog.dart' show confirmDestructive;
import 'note_editor_screen.dart';

/// Trashed notes, newest trash first.
class TrashScreen extends StatefulWidget {
  const TrashScreen({super.key});

  @override
  State<TrashScreen> createState() => _TrashScreenState();
}

class _TrashScreenState extends State<TrashScreen> {
  List<Note>? _notes;

  NotesService get _service => context.read<NotesService>();

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    final notes = await _service.getTrashedNotes();
    if (mounted) setState(() => _notes = notes);
  }

  void _toast(String text) => ScaffoldMessenger.of(context)
      .showSnackBar(SnackBar(content: Text(text), behavior: SnackBarBehavior.floating));

  Future<void> _open(Note note) async {
    String? password;
    if (note.isPasswordProtected && note.encryptedContent != null) {
      final unlocked = await unlockNote(context, note);
      if (unlocked == null) return;
      note = unlocked.note;
      password = unlocked.password;
    }
    if (!mounted) return;
    await Navigator.push(
      context,
      MaterialPageRoute(builder: (_) => NoteEditorScreen(note: note, isNew: false, password: password)),
    );
    await _load();
  }

  Future<void> _restore(Note note) async {
    final loc = AppLocalizations.of(context)!;
    await _service.restoreNote(note.id);
    _toast(loc.translate('trash_restored'));
    await _load();
  }

  Future<void> _purge(Note note) async {
    final loc = AppLocalizations.of(context)!;
    if (!await confirmDestructive(context, title: loc.translate('trash_delete_title'), ok: loc.translate('trash_delete'))) {
      return;
    }
    await _service.purgeNote(note.id);
    _toast(loc.translate('trash_deleted'));
    await _load();
  }

  Future<void> _empty() async {
    final loc = AppLocalizations.of(context)!;
    if (!await confirmDestructive(context, title: loc.translate('trash_empty_title'), ok: loc.translate('trash_empty_action'))) {
      return;
    }
    await _service.emptyTrash();
    _toast(loc.translate('trash_emptied'));
    await _load();
  }

  @override
  Widget build(BuildContext context) {
    final loc = AppLocalizations.of(context)!;
    final notes = _notes;
    return Scaffold(
      appBar: AppBar(
        title: Text(loc.translate('trash')),
        actions: [
          TextButton(
            onPressed: notes == null || notes.isEmpty ? null : _empty,
            child: Text(loc.translate('trash_empty_action')),
          ),
        ],
      ),
      body: notes == null
          ? const SizedBox.shrink()
          : notes.isEmpty
              ? Center(
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Icon(Icons.delete_outline, size: 56, color: Theme.of(context).colorScheme.onSurfaceVariant),
                      const SizedBox(height: AppTheme.spacingMd),
                      Text(loc.translate('trash_empty'),
                          style: TextStyle(fontSize: 16, color: Theme.of(context).colorScheme.onSurfaceVariant)),
                    ],
                  ),
                )
              : ListView.builder(
                  padding: const EdgeInsets.symmetric(vertical: AppTheme.spacingXs),
                  itemCount: notes.length,
                  itemBuilder: (context, i) => _TrashItem(
                    note: notes[i],
                    onTap: () => _open(notes[i]),
                    onRestore: () => _restore(notes[i]),
                    onDelete: () => _purge(notes[i]),
                  ),
                ),
    );
  }
}

class _TrashItem extends StatelessWidget {
  final Note note;
  final VoidCallback onTap;
  final VoidCallback onRestore;
  final VoidCallback onDelete;

  const _TrashItem({required this.note, required this.onTap, required this.onRestore, required this.onDelete});

  @override
  Widget build(BuildContext context) {
    final loc = AppLocalizations.of(context)!;
    final scheme = Theme.of(context).colorScheme;
    final locked = note.isPasswordProtected && note.encryptedContent != null;
    final preview = locked ? '🔒' : note.content.replaceAll(RegExp(r'\s+'), ' ').trim();
    return Container(
      margin: const EdgeInsets.symmetric(horizontal: AppTheme.spacingSm, vertical: AppTheme.spacingXs),
      decoration: BoxDecoration(
        color: scheme.surface,
        borderRadius: BorderRadius.circular(AppTheme.radiusLg),
        border: Border.all(color: scheme.outline),
        boxShadow: const [AppTheme.shadowXs],
      ),
      child: Material(
        color: Colors.transparent,
        child: InkWell(
          onTap: onTap,
          borderRadius: BorderRadius.circular(AppTheme.radiusLg),
          child: Padding(
            padding: const EdgeInsets.fromLTRB(AppTheme.spacingMd, AppTheme.spacingSm + 4, AppTheme.spacingSm, AppTheme.spacingSm + 4),
            child: Row(
              children: [
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        note.title.isEmpty ? 'Untitled' : note.title,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(fontSize: 16, fontWeight: FontWeight.w600, color: scheme.onSurface),
                      ),
                      if (preview.isNotEmpty) ...[
                        const SizedBox(height: 2),
                        Text(preview,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(fontSize: 14, color: scheme.onSurfaceVariant)),
                      ],
                      const SizedBox(height: 6),
                      Row(children: [
                        Icon(Icons.delete_outline, size: 12, color: scheme.onSurfaceVariant),
                        const SizedBox(width: 4),
                        Text(DateFormatter.format(note.deletedAt ?? note.updatedAt),
                            style: TextStyle(fontSize: 11, fontWeight: FontWeight.w500, color: scheme.onSurfaceVariant)),
                      ]),
                    ],
                  ),
                ),
                IconButton(
                  icon: const Icon(Icons.restore_from_trash_outlined),
                  tooltip: loc.translate('trash_restore'),
                  onPressed: onRestore,
                ),
                IconButton(
                  icon: const Icon(Icons.delete_forever_outlined, color: AppTheme.errorColor),
                  tooltip: loc.translate('trash_delete'),
                  onPressed: onDelete,
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
