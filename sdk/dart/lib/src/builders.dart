import 'client.dart';
import 'models.dart';

String encodeQueryComponent(String value) => Uri.encodeComponent(value);

String encodePathSegment(Object value) => Uri.encodeComponent(value.toString());

String buildEncodedQuery(List<MapEntry<String, String>> params) {
  if (params.isEmpty) return '';
  final qs = params
      .map((p) =>
          '${encodeQueryComponent(p.key)}=${encodeQueryComponent(p.value)}')
      .join('&');
  return '?$qs';
}

class _FilterClause {
  const _FilterClause(this.column, this.op, this.value);

  final String column;
  final FilterOp op;
  final String value;
}

String _filterValue(Object value) =>
    value is List ? value.join(',') : value.toString();

// ─── Select Builder ─────────────────────────────────────────────────

/// Fluent builder for `GET /api/{table}` queries.
///
/// ```dart
/// final users = await qail.from('users', User.fromJson)
///     .select(['id', 'name', 'email'])
///     .where('active', FilterOp.eq, 'true')
///     .desc('created_at')
///     .limit(10)
///     .all();
/// ```
class SelectBuilder<T> {
  SelectBuilder(this._client, this._table, this._decodeRow);

  final QailClient _client;
  final String _table;
  final RowDecoder<T> _decodeRow;

  String? _columns;
  final List<_FilterClause> _filters = [];
  final List<String> _sorts = [];
  int? _limit;
  int? _offset;
  final List<String> _expands = [];
  String? _distinct;
  String? _search;
  String? _searchColumns;
  bool _stream = false;

  /// Select specific columns.
  SelectBuilder<T> select(List<String> columns) {
    _columns = columns.join(',');
    return this;
  }

  /// Add a filter condition. List values are joined with commas
  /// (for [FilterOp.inList] / [FilterOp.notIn]).
  SelectBuilder<T> where(String column, FilterOp op, Object value) {
    _filters.add(_FilterClause(column, op, _filterValue(value)));
    return this;
  }

  /// Shorthand: `where(column, FilterOp.eq, value)`.
  SelectBuilder<T> eq(String column, Object value) =>
      where(column, FilterOp.eq, value);

  /// Sort ascending.
  SelectBuilder<T> asc(String column) {
    _sorts.add('$column:asc');
    return this;
  }

  /// Sort descending.
  SelectBuilder<T> desc(String column) {
    _sorts.add('$column:desc');
    return this;
  }

  /// Limit results.
  SelectBuilder<T> limit(int n) {
    _limit = n;
    return this;
  }

  /// Offset results.
  SelectBuilder<T> offset(int n) {
    _offset = n;
    return this;
  }

  /// Expand a FK relation via LEFT JOIN.
  SelectBuilder<T> expand(String relation) {
    _expands.add(relation);
    return this;
  }

  /// Expand as nested JSON objects.
  SelectBuilder<T> nested(String relation) {
    _expands.add('nested:$relation');
    return this;
  }

  /// Distinct on columns.
  SelectBuilder<T> distinct(List<String> columns) {
    _distinct = columns.join(',');
    return this;
  }

  /// Full-text search.
  SelectBuilder<T> search(String term, [List<String>? columns]) {
    _search = term;
    if (columns != null) _searchColumns = columns.join(',');
