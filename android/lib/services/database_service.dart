import '../database/database_helper.dart';
import '../models/note.dart';
import '../models/tag.dart';

class DatabaseService {
  final DatabaseHelper _db;

  DatabaseService([DatabaseHelper? helper]) : _db = helper ?? DatabaseHelper.instance;

  Future<void> initialize() async {
    await _db.database;
  }

  // Notes
  Future<String> createNote(Note note, {String? password}) async {
    return await _db.insertNote(note, password: password);
  }

  Future<List<Note>> getAllNotes() async {
    return await _db.getAllNotes();
  }

  Future<Note?> getNoteById(String id) async {
    return await _db.getNoteById(id);
  }

  Future<int> updateNote(Note note, {String? password}) async {
    return await _db.updateNote(note, password: password);
  }

  /// Saves only what the editor changed since [base]; see [DatabaseHelper.patchNote].
  Future<void> patchNote(Note base, Note edited, {String? password}) =>
      _db.patchNote(base, edited, password: password);

  /// Moves the note to the trash.
  Future<int> trashNote(String id) async {
    return await _db.trashNote(id);
  }

  Future<int> restoreNote(String id) async {
    return await _db.restoreNote(id);
  }

  /// Deletes a trashed note for good.
  Future<void> purgeNote(String id) async {
    await _db.purgeNote(id);
  }

  Future<void> emptyTrash() async {
    await _db.emptyTrash();
  }

  Future<List<Note>> getTrashedNotes() async {
    return await _db.getTrashedNotes();
  }

  Future<int> trashCount() => _db.trashCount();

  Future<List<Note>> searchNotes(String query) async {
    return await _db.searchNotes(query);
  }

  // Tags
  Future<String> createTag(Tag tag) async {
    return await _db.insertTag(tag);
  }

  Future<List<Tag>> getAllTags() async {
    return await _db.getAllTags();
  }

  Future<Tag?> getTagById(String id) async {
    return await _db.getTagById(id);
  }

  Future<int> updateTag(Tag tag) async {
    return await _db.updateTag(tag);
  }

  Future<int> deleteTag(String id) async {
    return await _db.deleteTag(id);
  }

  // Settings
  Future<void> saveSetting(String key, String value) async {
    await _db.saveSetting(key, value);
  }

  Future<String?> getSetting(String key) async {
    return await _db.getSetting(key);
  }
}

