import 'package:flutter/material.dart';
import '../l10n/app_localizations.dart';
import '../services/sync_service.dart' show passphraseMin;

/// Asks for a sync passphrase. [create]: a new sync location, with an "Encrypt end-to-end" switch and a confirmation;
/// otherwise the passphrase of an existing encrypted one. [onSubmit] gets the passphrase (null = not encrypted) and
/// returns an error text, or null when it worked; the dialog stays open on an error.
class SyncPassphraseDialog extends StatefulWidget {
  final bool create;
  final Future<String?> Function(String? passphrase) onSubmit;

  const SyncPassphraseDialog({super.key, required this.create, required this.onSubmit});

  @override
  State<SyncPassphraseDialog> createState() => _SyncPassphraseDialogState();
}

class _SyncPassphraseDialogState extends State<SyncPassphraseDialog> {
  final _pass = TextEditingController();
  final _confirm = TextEditingController();
  bool _encrypt = false;
  bool _busy = false;
  String? _error;

  bool get _asks => !widget.create || _encrypt;

  @override
  void dispose() {
    _pass.dispose();
    _confirm.dispose();
    super.dispose();
  }

  String? _invalid(AppLocalizations loc) {
    if (!_asks) return null;
    if (_pass.text.length < passphraseMin) return loc.translate('sync_passphrase_short');
    if (widget.create && _pass.text != _confirm.text) return loc.translate('sync_passphrase_mismatch');
    return null;
  }

  Future<void> _submit() async {
    final loc = AppLocalizations.of(context)!;
    final problem = _invalid(loc);
    if (problem != null) return setState(() => _error = problem);
    setState(() {
      _busy = true;
      _error = null;
    });
    final error = await widget.onSubmit(_asks ? _pass.text : null);
    if (!mounted) return;
    if (error == null) return Navigator.pop(context);
    setState(() {
      _busy = false;
      _error = error;
    });
  }

  @override
  Widget build(BuildContext context) {
    final loc = AppLocalizations.of(context)!;
    return AlertDialog(
      title: Text(loc.translate(widget.create ? 'sync_setup' : 'sync_unlock_title')),
      content: SingleChildScrollView(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            if (!widget.create) Text(loc.translate('sync_unlock_help')),
            if (widget.create)
              SwitchListTile(
                contentPadding: EdgeInsets.zero,
                title: Text(loc.translate('sync_encrypt_option')),
                value: _encrypt,
                onChanged: _busy ? null : (v) => setState(() => _encrypt = v),
              ),
            if (_asks)
              TextField(
                controller: _pass,
                obscureText: true,
                autofocus: !widget.create,
                enabled: !_busy,
                maxLength: 1024,
                decoration: InputDecoration(labelText: loc.translate('sync_passphrase_label'), counterText: ''),
                onSubmitted: widget.create ? null : (_) => _submit(),
              ),
            if (_asks && widget.create) ...[
              TextField(
                controller: _confirm,
                obscureText: true,
                enabled: !_busy,
                maxLength: 1024,
                decoration: InputDecoration(labelText: loc.translate('sync_passphrase_confirm'), counterText: ''),
                onSubmitted: (_) => _submit(),
              ),
              const SizedBox(height: 8),
              Text(loc.translate('sync_passphrase_warning'),
                  style: TextStyle(fontSize: 12, color: Theme.of(context).colorScheme.error)),
            ],
            if (_error != null)
              Padding(
                padding: const EdgeInsets.only(top: 8),
                child: Text(_error!, style: TextStyle(color: Theme.of(context).colorScheme.error)),
              ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: _busy ? null : () => Navigator.pop(context),
          child: Text(loc.translate('cancel')),
        ),
        FilledButton(
          onPressed: _busy ? null : _submit,
          child: Text(loc.translate(widget.create ? 'sync_setup' : 'sync_unlock')),
        ),
      ],
    );
  }
}
