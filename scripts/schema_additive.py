#!/usr/bin/env python3
"""Derive the additive repair between two Core schemas, or refuse a change that needs a DATA_EPOCH bump."""

import sys
sys.dont_write_bytecode = True
import argparse
from contextlib import closing
from pathlib import Path
import re
import sqlite3
import subprocess

ROOT = Path(__file__).resolve().parent.parent
SCHEMA = 'apps/core/migrations/1_initial.sql'
GUARD = 'apps/core/src/store/schema_guard.rs'
EPOCH = 'crates/control/src/lib.rs'


class NotAdditive(ValueError):
    pass


def sql_tokens(sql):
    """Mirror schema_guard.rs: ignore formatting and identifier quoting, keep string literals."""
    tokens, i = [], 0
    while i < len(sql):
        c = sql[i]
        if c.isspace() or c == ';':
            i += 1
        elif sql.startswith('--', i):
            end = sql.find('\n', i)
            i = len(sql) if end < 0 else end
        elif sql.startswith('/*', i):
            end = sql.find('*/', i + 2)
            i = len(sql) if end < 0 else end + 2
        elif c in '\'"`[':
            close, value, i = ']' if c == '[' else c, '', i + 1
            while i < len(sql):
                if sql[i] == close:
                    i += 1
                    if c != '[' and i < len(sql) and sql[i] == close:
                        value += close
                        i += 1
                        continue
                    break
                value += sql[i]
                i += 1
            tokens.append("'" + value.replace("'", "''") + "'" if c == "'" else value.lower())
        elif c.isalnum() or c == '_':
            start = i
            while i < len(sql) and (sql[i].isalnum() or sql[i] == '_'):
                i += 1
            tokens.append(sql[start:i].lower())
        else:
            tokens.append(c)
            i += 1
    return tokens


def read_shape(db):
    """Read the tables, columns, indexes and constraints that schema_guard.rs compares."""
    shape = {}
    for (table,) in db.execute("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").fetchall():
        quoted = table.replace('"', '""')
        columns = {name: (kind.strip().upper(), bool(notnull), None if default is None else default.strip(), pk)
                   for _, name, kind, notnull, default, pk in db.execute(f'PRAGMA table_info("{quoted}")')}
        sql = db.execute("SELECT sql FROM sqlite_master WHERE type='table' AND name=?", (table,)).fetchone()[0]
        tokens = sql_tokens(sql)
        checks = []
        for offset, token in enumerate(tokens):
            if token != 'check' or tokens[offset + 1:offset + 2] != ['(']:
                continue
            depth, expression = 0, []
            for item in tokens[offset + 1:]:
                depth += (item == '(') - (item == ')')
                expression.append(item)
                if depth == 0:
                    break
            checks.append(expression)
        keys = {}
        for key, seq, target, source, to, on_update, on_delete, match in db.execute(
                'SELECT id, seq, "table", "from", "to", on_update, on_delete, "match" FROM pragma_foreign_key_list(?) ORDER BY id, seq', (table,)):
            keys.setdefault(key, []).append((seq, target, source, to is None, to or '', on_update, on_delete, match))
        indexes = {}
        for name, unique, origin, partial in db.execute('SELECT name, "unique", origin, partial FROM pragma_index_list(?)', (table,)).fetchall():
            parts = tuple(db.execute('SELECT CASE WHEN cid >= 0 THEN 0 ELSE cid END, name, desc, coll, key '
                                     'FROM pragma_index_xinfo(?) ORDER BY seqno', (name,)))
            row = db.execute("SELECT sql FROM sqlite_master WHERE type='index' AND name=?", (name,)).fetchone()
            definition = None
            if row and row[0] is not None:
                index_tokens = sql_tokens(row[0])
                definition = tuple(index_tokens[index_tokens.index('on') + 1:] if 'on' in index_tokens else index_tokens)
            indexes[name] = {'shape': (bool(unique), origin, bool(partial), parts, definition),
                             'sql': row[0] if row else None}
        shape[table] = {'sql': sql, 'columns': columns, 'indexes': indexes,
                        'constraints': (sorted(checks), sorted(keys.values()), 'deferrable' in tokens)}
    return shape


def load(sql):
    db = sqlite3.connect(':memory:')
    db.executescript(sql)
    return db


def other_objects(db):
    return set(db.execute("SELECT type, name, sql FROM sqlite_master WHERE type IN ('trigger', 'view')"))


def column_definition(create, column):
    """Return the exact column definition from a CREATE TABLE statement, without comments."""
    body = create[create.index('(') + 1:create.rindex(')')]
    items, current, depth, i = [], '', 0, 0
    while i < len(body):
        c = body[i]
        if body.startswith('--', i) or body.startswith('/*', i) or c.isspace():
            # Comments and whitespace outside quotes separate tokens; literals keep their bytes.
            if body.startswith('--', i):
                end = body.find('\n', i)
                i = len(body) if end < 0 else end
            elif body.startswith('/*', i):
                end = body.find('*/', i + 2)
                i = len(body) if end < 0 else end + 2
            else:
                i += 1
            if current and not current.endswith(' '):
                current += ' '
            continue
        if c in '\'"`[':
            close = ']' if c == '[' else c
            end = i + 1
            while end < len(body):
                if body[end] == close:
                    if c != '[' and body[end + 1:end + 2] == close:
                        end += 2
                        continue
                    break
                end += 1
            current += body[i:end + 1]
            i = end + 1
            continue
        depth += (c == '(') - (c == ')')
        if c == ',' and depth == 0:
            items.append(current)
            current = ''
        else:
            current += c
        i += 1
    items.append(current)
    for item in items:
        tokens = sql_tokens(item)
        if tokens and tokens[0] == column.lower():
            return item.strip()
    raise NotAdditive(f'{column}: definition not found')


def derived_objects(guard_source):
    """Core rebuilds these projections itself, so the repair must leave them missing."""
    tables = re.search(r'const DERIVED_TABLES: &\[&str\] = &\[(.*?)\];', guard_source, re.S)
    indexes = re.search(r'const DERIVED_INDEXES: &\[\(&str, &str\)\] = &\[(.*?)\];', guard_source, re.S)
    if not tables or not indexes:
        raise ValueError('schema_guard.rs derived object lists are missing')
    return (frozenset(re.findall(r'"(\w+)"', tables[1])),
            frozenset(re.findall(r'\(\s*"\w+",\s*"(\w+)",?\s*\)', indexes[1])))


def repair(old_sql, new_sql, derived=(frozenset(), frozenset())):
    """Return (statements, summary) that upgrade the old schema to the new one, or raise NotAdditive."""
    derived_tables, derived_indexes = derived
    with closing(load(old_sql)) as old_db, closing(load(new_sql)) as new_db:
        old, new = read_shape(old_db), read_shape(new_db)
        problems = [f'{kind} {name}: trigger or view changed'
                    for kind, name, _ in sorted(other_objects(old_db) ^ other_objects(new_db))]
    statements, summary = [], {'tables': [], 'columns': [], 'indexes': []}
    problems += [f'{table}: table dropped' for table in old if table not in new]
    for table, target in new.items():
        source = old.get(table)
        if source is None:
            if table not in derived_tables:
                statements.append(target['sql'] + ';')
                summary['tables'].append(table)
            source = {'columns': target['columns'], 'indexes': {},
                      'constraints': target['constraints']}
        elif table in derived_tables:
            # Core only rebuilds a missing projection, so a changed one is dropped instead of altered.
            if (source['columns'], source['constraints']) != (target['columns'], target['constraints']):
                statements.append('DROP TABLE `' + table.replace('`', '``') + '`;')
                summary['tables'].append(table)
                continue
        elif source['constraints'] != target['constraints']:
            problems.append(f'{table}: CHECK or foreign key constraints changed')
        for column, shape in source['columns'].items():
            if column not in target['columns']:
                problems.append(f'{table}.{column}: column dropped')
            elif shape != target['columns'][column]:
                problems.append(f'{table}.{column}: type, nullability, default or primary key changed')
        for column, (_, notnull, default, pk) in target['columns'].items():
            if column in source['columns']:
                continue
            if pk or (notnull and default is None):
                problems.append(f'{table}.{column}: new column is NOT NULL without DEFAULT or part of the primary key')
                continue
            if default is not None and (default.startswith('(') or default.upper() in ('CURRENT_TIME', 'CURRENT_DATE', 'CURRENT_TIMESTAMP')):
                problems.append(f'{table}.{column}: new column has a non-constant DEFAULT')
                continue
            quoted = '`' + table.replace('`', '``') + '`'
            statements.append(f"ALTER TABLE {quoted} ADD COLUMN {column_definition(target['sql'], column)};")
            summary['columns'].append(f'{table}.{column}')
        problems += [f'{table}.{index}: index dropped' for index in source['indexes'] if index not in target['indexes']]
        for index, shape in target['indexes'].items():
            if index in source['indexes']:
                if source['indexes'][index]['shape'] == shape['shape']:
                    continue
                if index in derived_indexes:
                    statements.append('DROP INDEX `' + index.replace('`', '``') + '`;')
                    summary['indexes'].append(f'{table}.{index}')
                else:
                    problems.append(f'{table}.{index}: index definition changed')
            elif shape['sql'] is None:
                if table in old:
                    problems.append(f'{table}.{index}: new implicit UNIQUE or PRIMARY KEY index')
            elif index not in derived_indexes and (table in old or table not in derived_tables):
                statements.append(shape['sql'] + ';')
                summary['indexes'].append(f'{table}.{index}')
    if problems:
        raise NotAdditive('; '.join(sorted(problems)))
    # Prove the repair reproduces every object the new Core validates.
    with closing(load(old_sql)) as check:
        try:
            for statement in statements:
                check.execute(statement)
        except sqlite3.Error as error:
            raise NotAdditive(f'repair statement refused by SQLite: {error}') from error
        repaired = read_shape(check)
    # Like schema_guard.rs, only a missing derived table or a missing derived index is left for Core to rebuild.
    for table, target in new.items():
        got = repaired.get(table)
        if got is None and table in derived_tables:
            continue
        if got is None:
            raise NotAdditive(f'{table}: repair does not reproduce the new schema')
        wanted = {name: index['shape'] for name, index in target['indexes'].items()
                  if name not in derived_indexes or name in got['indexes']}
        if (got['columns'] != target['columns'] or got['constraints'] != target['constraints']
                or {name: got['indexes'][name]['shape'] for name in wanted if name in got['indexes']} != wanted):
            raise NotAdditive(f'{table}: repair does not reproduce the new schema')
    return statements, summary


MASTER_QUERY = ("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' "
                "ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1 ELSE 2 END, rowid")


def master_sql(db):
    """Dump the stored definitions of a live database in a replayable order."""
    return [sql for (sql,) in db.execute(MASTER_QUERY)]


def from_master(definitions):
    """Rebuild schema text from sqlite_master definitions so repair() can compare a live database."""
    if not isinstance(definitions, list) or not all(isinstance(sql, str) for sql in definitions):
        raise ValueError('invalid live schema definitions')
    return ''.join(sql + ';\n' for sql in definitions)


def describe(summary):
    return ' '.join(f'{kind}={",".join(names)}' for kind, names in summary.items() if names) or 'none'


def apply(path, statements):
    """Apply the repair to an existing database in one transaction."""
    with closing(sqlite3.connect(path, timeout=30, isolation_level=None)) as db:
        db.execute('BEGIN IMMEDIATE')
        try:
            for statement in statements:
                db.execute(statement)
            db.execute('COMMIT')
        except BaseException:
            db.execute('ROLLBACK')
            raise


def data_epoch(source):
    found = re.search(r'pub const DATA_EPOCH: u32 = (\d+);', source)
    if not found:
        raise ValueError('DATA_EPOCH declaration is missing')
    return int(found[1])


def check(base):
    def at_base(path):
        result = subprocess.run(['git', 'show', f'{base}:{path}'], cwd=ROOT, capture_output=True, text=True)
        return result.stdout if result.returncode == 0 else None
    old_sql = at_base(SCHEMA)
    new_sql = (ROOT / SCHEMA).read_text()
    if old_sql is None or old_sql == new_sql:
        print('Core schema unchanged against the base')
        return
    old_epoch = at_base(EPOCH)
    if old_epoch is not None and data_epoch(old_epoch) != data_epoch((ROOT / EPOCH).read_text()):
        print('DATA_EPOCH changed; existing Node data is rebuilt instead of repaired')
        return
    try:
        statements, summary = repair(old_sql, new_sql, derived_objects((ROOT / GUARD).read_text()))
    except NotAdditive as error:
        raise SystemExit(f'Core schema change is not additive and needs a DATA_EPOCH bump: {error}')
    print(f'Additive Core schema change ({describe(summary)}). For reference, a Node on the base schema needs:')
    print('\n'.join(statements) or '-- no statements: Core rebuilds the derived objects itself')
    print('The production deployment computes the exact DDL against the live Node and refuses until it is applied.')


def self_test():
    from unittest import TestCase
    import tempfile
    test = TestCase()
    base = ("CREATE TABLE `items` (`id` text NOT NULL, `body` text NOT NULL, `kind` integer NOT NULL DEFAULT 0, "
            "PRIMARY KEY (`id`), CHECK (kind >= 0));\nCREATE INDEX `items_kind` ON `items` (`kind`);\n")

    def changed(old, new):
        return base.replace(old, new)

    nullable = changed(', PRIMARY', ', `quotes` text NULL, PRIMARY')
    test.assertEqual(repair(base, nullable)[0], ['ALTER TABLE `items` ADD COLUMN `quotes` text NULL;'])
    defaulted = changed(', PRIMARY', ", `owner_key` text NOT NULL DEFAULT '', PRIMARY")
    test.assertEqual(repair(base, defaulted), (["ALTER TABLE `items` ADD COLUMN `owner_key` text NOT NULL DEFAULT '';"],
                                               {'tables': [], 'columns': ['items.owner_key'], 'indexes': []}))
    table = base + "CREATE TABLE `marks` (`id` text NOT NULL, PRIMARY KEY (`id`));\nCREATE INDEX `marks_id` ON `marks` (`id` DESC);\n"
    statements, summary = repair(base, table)
    test.assertEqual(statements, ['CREATE TABLE `marks` (`id` text NOT NULL, PRIMARY KEY (`id`));',
                                  'CREATE INDEX `marks_id` ON `marks` (`id` DESC);'])
    test.assertEqual(describe(summary), 'tables=marks indexes=marks.marks_id')
    index = base + 'CREATE INDEX `items_body` ON `items` (`body`) WHERE kind > 0;\n'
    test.assertEqual(repair(base, index)[0], ['CREATE INDEX `items_body` ON `items` (`body`) WHERE kind > 0;'])
    test.assertEqual(repair(base, table, (frozenset({'marks'}), frozenset()))[0], [])
    test.assertEqual(repair(base, index, (frozenset(), frozenset({'items_body'})))[0], [])
    commented = changed(', PRIMARY', ", -- reply quotes, as JSON\n `quotes` text NULL /* nullable */, PRIMARY")
    test.assertEqual(repair(base, commented)[0], ['ALTER TABLE `items` ADD COLUMN `quotes` text NULL;'])
    test.assertEqual(repair(base, base)[0], [])
    spaced = changed(', PRIMARY', ", `tag` text NOT NULL DEFAULT 'a  b' /* two spaces */, PRIMARY")
    test.assertEqual(repair(base, spaced)[0], ["ALTER TABLE `items` ADD COLUMN `tag` text NOT NULL DEFAULT 'a  b';"])
    # An existing derived table still needs its new non-derived index; a new derived table is left to Core.
    lookup = "CREATE TABLE `lookup` (`id` text NOT NULL, `at` integer NULL, PRIMARY KEY (`id`));\n"
    indexed = base + lookup + 'CREATE INDEX `lookup_at` ON `lookup` (`at`);\n'
    derived_lookup = (frozenset({'lookup'}), frozenset())
    test.assertEqual(repair(base + lookup, indexed, derived_lookup)[0], ['CREATE INDEX `lookup_at` ON `lookup` (`at`);'])
    test.assertEqual(repair(base, indexed, derived_lookup)[0], [])
    test.assertEqual(repair(base + lookup, indexed, (frozenset({'lookup'}), frozenset({'lookup_at'})))[0], [])
    # A changed projection is dropped so Core rebuilds it with fresh rows, never altered in place.
    widened = lookup.replace('NULL, PRIMARY', 'NULL, `seen` text NULL, PRIMARY')
    test.assertEqual(repair(base + lookup, base + widened, derived_lookup)[0], ['DROP TABLE `lookup`;'])
    moved = (frozenset({'lookup'}), frozenset({'lookup_at'}))
    test.assertEqual(repair(indexed, indexed.replace('(`at`)', '(`at`, `id`)'), moved)[0], ['DROP INDEX `lookup_at`;'])
    with closing(load(nullable)) as db:
        test.assertEqual(repair(from_master(master_sql(db)), nullable)[0], [])
    with closing(load(base)) as db:
        db.execute('ALTER TABLE `items` ADD COLUMN `quotes` text NULL')
        test.assertEqual(repair(from_master(master_sql(db)), nullable)[0], [])
    with closing(load(base)) as db:
        test.assertEqual(repair(from_master(master_sql(db)), nullable)[0],
                         ['ALTER TABLE `items` ADD COLUMN `quotes` text NULL;'])
    with test.assertRaises(ValueError):
        from_master([None])
    for new, reason in ((changed('`body` text', '`body` integer'), 'items.body'),
                        (changed('`body` text NOT NULL, ', ''), 'column dropped'),
                        (changed(', PRIMARY', ', `owner` text NOT NULL, PRIMARY'), 'NOT NULL without DEFAULT'),
                        (changed('DEFAULT 0', 'DEFAULT 1'), 'items.kind'),
                        (changed('kind >= 0', 'kind > 0'), 'CHECK'),
                        (changed(', PRIMARY', ', `tag` text NULL UNIQUE, PRIMARY'), 'implicit'),
                        (changed(', PRIMARY', ', `n` integer NULL CHECK (n > 0), PRIMARY'), 'CHECK'),
                        (changed('(`kind`)', '(`kind`, `body`)'), 'index definition changed'),
                        (changed('CREATE INDEX `items_kind` ON `items` (`kind`);\n', ''), 'index dropped'),
                        (changed(', PRIMARY', ', `at` text NOT NULL DEFAULT CURRENT_TIMESTAMP, PRIMARY'), 'non-constant'),
                        ('', 'table dropped')):
        with test.assertRaisesRegex(NotAdditive, reason):
            repair(base, new)
    guard = ('const DERIVED_TABLES: &[&str] = &[\n    "lookup",\n];\nconst DERIVED_INDEXES: &[(&str, &str)] = &[\n'
             '    ("events", "events_input"),\n    (\n        "lookup",\n        "lookup_observed",\n    ),\n];\n')
    test.assertEqual(derived_objects(guard), (frozenset({'lookup'}), frozenset({'events_input', 'lookup_observed'})))
    test.assertEqual(data_epoch('pub const DATA_EPOCH: u32 = 1;'), 1)
    # The real Core schema must stay readable, and derived projections must stay out of the repair.
    current = (ROOT / SCHEMA).read_text()
    derived = derived_objects((ROOT / GUARD).read_text())
    test.assertTrue(derived[0] and derived[1])
    test.assertEqual(repair(current, current, derived)[0], [])
    with closing(load(current)) as db:
        test.assertEqual(repair(from_master(master_sql(db)), current, derived)[0], [])
    messages_match = re.search(r'^CREATE TABLE `messages` .*$', current, re.M)
    if messages_match:
        messages = messages_match[0]
        without = current.replace(messages, messages.replace(', `quotes` text NULL', ''))
        if without != current:
            statements, summary = repair(without, current, derived)
            test.assertEqual(statements, ['ALTER TABLE `messages` ADD COLUMN `quotes` text NULL;'])
            test.assertEqual(describe(summary), 'columns=messages.quotes')
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / 'node.sqlite3'
        with closing(sqlite3.connect(path)) as db:
            db.executescript(base)
            db.execute("INSERT INTO items(id, body) VALUES('a', 'kept')")
            db.commit()
        apply(path, repair(base, nullable)[0])
        with closing(sqlite3.connect(path)) as db:
            test.assertEqual(db.execute('SELECT id, body, kind, quotes FROM items').fetchall(), [('a', 'kept', 0, None)])
        with test.assertRaises(sqlite3.Error):
            apply(path, ['ALTER TABLE `items` ADD COLUMN `late` text NULL;', 'ALTER TABLE `missing` ADD COLUMN `x` text;'])
        with closing(sqlite3.connect(path)) as db:
            test.assertNotIn('late', [row[1] for row in db.execute('PRAGMA table_info(items)')])
    print('additive schema repair self-test passed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--self-test', action='store_true')
    sub = parser.add_subparsers(dest='command')
    sub.add_parser('check', help='compare the working tree schema with a base revision').add_argument('--base', required=True)
    args = parser.parse_args()
    if args.self_test:
        self_test()
    elif args.command == 'check':
        check(args.base)
    else:
        parser.error('Select check or --self-test')


if __name__ == '__main__':
    main()
