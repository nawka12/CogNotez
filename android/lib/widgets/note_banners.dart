import 'package:flutter/material.dart';
import '../l10n/app_localizations.dart';
import '../utils/app_theme.dart';

/// A card above the note: icon, title, one line, and a few actions.
class _Banner extends StatelessWidget {
  final IconData icon;
  final Color accent;
  final String title;
  final String? body;
  final List<Widget> actions;

  const _Banner({
    required this.icon,
    required this.accent,
    required this.title,
    this.body,
    required this.actions,
  });

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Container(
      margin: const EdgeInsets.fromLTRB(AppTheme.spacingMd, AppTheme.spacingSm,
          AppTheme.spacingMd, AppTheme.spacingXs),
      padding: const EdgeInsets.all(AppTheme.spacingMd),
      decoration: BoxDecoration(
        color: accent.withValues(alpha: 0.12),
        borderRadius: BorderRadius.circular(AppTheme.radiusLg),
        border: Border.all(color: accent.withValues(alpha: 0.5)),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Icon(icon, color: accent, size: 22),
          const SizedBox(width: AppTheme.spacingSm + 4),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(title,
                    style: TextStyle(
                        fontSize: 15,
                        fontWeight: FontWeight.w600,
                        color: scheme.onSurface)),
                if (body != null) ...[
                  const SizedBox(height: 4),
                  Text(body!,
                      style: TextStyle(
                          fontSize: 13.5,
                          height: 1.35,
                          color: scheme.onSurfaceVariant)),
                ],
                const SizedBox(height: AppTheme.spacingSm + 4),
                Wrap(spacing: AppTheme.spacingSm, runSpacing: 4, children: actions),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

Widget _action(BuildContext context, String label, VoidCallback onPressed,
    {IconData? icon, Color? color}) {
  final scheme = Theme.of(context).colorScheme;
  final style = OutlinedButton.styleFrom(
    foregroundColor: color ?? scheme.onSurface,
    visualDensity: VisualDensity.compact,
    side: BorderSide(color: color?.withValues(alpha: 0.6) ?? scheme.outline),
  );
  return icon == null
      ? OutlinedButton(onPressed: onPressed, style: style, child: Text(label))
      : OutlinedButton.icon(
          onPressed: onPressed,
          style: style,
          icon: Icon(icon, size: 16),
          label: Text(label));
}

/// Shown above a trashed note: read-only, with Restore and Delete forever.
class TrashBanner extends StatelessWidget {
  final VoidCallback onRestore;
  final VoidCallback onDelete;

  const TrashBanner({super.key, required this.onRestore, required this.onDelete});

  @override
  Widget build(BuildContext context) {
    final loc = AppLocalizations.of(context)!;
    return _Banner(
      icon: Icons.delete_outline,
      accent: AppTheme.errorColor,
      title: loc.translate('trash_banner'),
      actions: [
        _action(context, loc.translate('trash_restore'), onRestore, icon: Icons.restore_from_trash_outlined),
        _action(context, loc.translate('trash_delete'), onDelete,
            icon: Icons.delete_forever_outlined, color: AppTheme.errorColor),
      ],
    );
  }
}

/// Shown above a conflicted copy made by sync. [originalTitle] is null when the original no longer exists.
class ConflictBanner extends StatelessWidget {
  final String? originalTitle;
  final VoidCallback onOpenOriginal;
  final VoidCallback onKeepBoth;
  final VoidCallback onTrash;

  const ConflictBanner({
    super.key,
    required this.originalTitle,
    required this.onOpenOriginal,
    required this.onKeepBoth,
    required this.onTrash,
  });

  @override
  Widget build(BuildContext context) {
    final loc = AppLocalizations.of(context)!;
    return _Banner(
      icon: Icons.call_split,
      accent: AppTheme.warningColor,
      title: loc.translate('conflict_banner'),
      body: originalTitle == null
          ? loc.translate('conflict_body_gone')
          : loc.format('conflict_body', {'title': originalTitle!}),
      actions: [
        if (originalTitle != null) _action(context, loc.translate('conflict_open'), onOpenOriginal),
        _action(context, loc.translate('conflict_keep'), onKeepBoth),
        _action(context, loc.translate('conflict_trash'), onTrash, icon: Icons.delete_outline),
      ],
    );
  }
}
