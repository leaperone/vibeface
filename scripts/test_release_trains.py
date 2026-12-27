#!/usr/bin/env python3
"""Exercise independent source selection and real archive composition without publication."""

import sys
sys.dont_write_bytecode = True
import release_archive
import release_assembly
import release_context
import release_format
import release_inventory
import release_source
import copy
from datetime import datetime
from io import StringIO
import json
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest
import zipfile
from unittest.mock import patch

import hourly


class ReleaseTrains(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        from tests.release.support import fixture_repository
        cls.fixture_temporary, cls.fixture_root, cls.fixture_environment = fixture_repository()
        cls.root_patch = patch.object(release_context, 'ROOT', cls.fixture_root)
        cls.environment_patch = patch.dict(os.environ, cls.fixture_environment, clear=True)
        cls.root_patch.start()
        cls.environment_patch.start()

    @classmethod
    def tearDownClass(cls):
        cls.environment_patch.stop()
        cls.root_patch.stop()
        cls.fixture_temporary.cleanup()

    def test_release_owners_are_common_inputs_and_tests_are_not(self):
        from tests.release.support import MODULES
        for module in MODULES:
            self.assert_changed_inputs('scripts/' + module + '.py', set(release_format.APPS))
        self.assert_changed_inputs('scripts/tests/release/test_cli.py', set())

    def test_node_release_inputs_follow_actual_consumers(self):
        for name in ('release-contract.mjs', 'release-metadata.mjs'):
            self.assert_changed_inputs('scripts/' + name, {'cli', 'desktop'})
        for name in ('windows-signing.mjs', 'private-control.mjs'):
            self.assert_changed_inputs('scripts/' + name, {'core', 'cli', 'desktop'})
        self.assert_changed_inputs('scripts/sealed-runtime.mjs', {'desktop'})
        self.assert_changed_inputs('scripts/test-release-contract.mjs', set())
        self.assert_changed_inputs('scripts/fixtures/release-contract.json', {'cli', 'desktop'})

    def test_portable_desktop_zip_accepts_epoch_runtime_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / 'application'
            binary = source / 'runtime/vibeface-core'
            binary.parent.mkdir(parents=True)
            binary.write_bytes(b'signed runtime bytes')
            binary.chmod(0o755)
            os.utime(binary, (0, 0))
            output = root / 'desktop.zip'
            result = subprocess.run([sys.executable, str(release_context.ROOT / 'scripts/zip-directory.py'),
                                     str(source), str(output)], capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            with zipfile.ZipFile(output) as archive:
                self.assertEqual(archive.namelist(), ['runtime/vibeface-core'])
                self.assertEqual(archive.read('runtime/vibeface-core'), b'signed runtime bytes')
                info = archive.getinfo('runtime/vibeface-core')
                self.assertEqual(info.date_time, (1980, 1, 1, 0, 0, 0))
                self.assertEqual((info.external_attr >> 16) & 0o777, 0o755)
            self.assertEqual(binary.stat().st_mtime, 0)
            self.assertEqual(binary.read_bytes(), b'signed runtime bytes')

    def test_desktop_zip_helper_is_a_desktop_build_input(self):
        self.assert_changed_inputs('scripts/zip-directory.py', {'desktop'})

    def test_coordinator_changes_do_not_rebuild_applications(self):
        self.assert_changed_inputs('scripts/hourly.py', set())

    def test_core_coordinator_never_schedules_clients_or_website(self):
        with (patch.object(hourly, 'require_coordinator_context'),
              patch.object(release_context, 'git'),
              patch.object(hourly, 'green_main', return_value='a' * 40),
              patch.object(hourly, 'latest_release_tags', return_value={}) as latest,
              patch.object(hourly, 'reconcile_app', return_value={'status': 'unchanged'}) as reconcile,
              patch('sys.stdout', new_callable=StringIO)):
            result = hourly.run_hourly(datetime.fromisoformat('2026-11-18T02:17:00Z'))
        self.assertEqual(result, {'core': {'status': 'unchanged'}})
        latest.assert_called_once_with(('core',))
        reconcile.assert_called_once_with('core', 'a' * 40, '20261118021700', {}, None)
        with self.assertRaisesRegex(ValueError, 'no scheduled release'):
            hourly.reconcile_app('www', 'a' * 40, '20261118021700', {}, None)

    def test_hourly_coordinator_marks_older_batch_superseded_by_newer_core_release(self):
        newer = 'core-v0.0.1-hourly.20261118022000'
        with (patch.object(hourly, 'require_coordinator_context'),
              patch.object(release_context, 'git'),
              patch.object(hourly, 'green_main', return_value='a' * 40),
              patch.object(hourly, 'latest_release_tags', return_value={'core': newer}),
              patch.object(release_source, 'hourly_version', return_value='0.0.1-hourly.20261118021700'),
              patch.object(hourly, 'reconcile_app') as reconcile,
              patch('sys.stdout', new_callable=StringIO)):
            result = hourly.run_hourly(datetime.fromisoformat('2026-11-18T02:17:00Z'))
        self.assertEqual(result, {'core': {'status': 'superseded', 'tag': newer}})
        reconcile.assert_not_called()

    def test_core_gap_summary_records_pending_status_and_warns_without_writing(self):
        summary = Path(self.fixture_temporary.name) / 'summary'
        runs = {'workflow_runs': [{'updated_at': '2026-11-17T23:17:00Z'}]}
        with (patch.dict(os.environ, {'GITHUB_STEP_SUMMARY': str(summary)}),
              patch.object(hourly, 'api', return_value=runs) as api,
              patch('sys.stdout', new_callable=StringIO) as log):
            hourly.report_core_lag(datetime.fromisoformat('2026-11-18T02:17:00Z'), 'a' * 40, {'status': 'in_progress'})
            api.assert_called_once_with('actions/workflows/hourly.yml/runs?branch=main&status=success&per_page=1')
            self.assertIn('::warning::', log.getvalue())
        self.assertIn('"gap_seconds": 10800', summary.read_text())
        self.assertIn('in_progress', summary.read_text())
        summary.unlink()

    def test_coordinator_requires_the_release_app_tag_token(self):
        with patch.dict(os.environ, {'GH_TOKEN': 'offline', 'GITHUB_REPOSITORY': hourly.REPO,
                                     'GITHUB_REF': 'refs/heads/main', 'RELEASE_TAG_TOKEN': ''}, clear=True):
            with self.assertRaisesRegex(ValueError, 'coordinator requires the release App tag token'):
                hourly.require_coordinator_context()

    def test_generated_commit_must_be_signed_and_match_the_local_release_tree(self):
        base, source = 'a' * 40, 'b' * 40
        proof = dict(sha=source, tree={'sha': 'tree'}, message='chore(release): core hourly 20261118020000',
                     author={'email': release_source.BOT, 'name': 'github-actions[bot]'},
                     committer={'email': 'noreply@github.com', 'name': 'GitHub'},
                     parents=[{'sha': base}], verification={'verified': True, 'reason': 'valid'})
        valid_cases = (
            {},
            {'committer': {'email': 'noreply@github.com'}},
            {'committer': {'email': release_source.BOT, 'name': 'github-actions[bot]'}},
            {'author': {'email': release_source.BOT}, 'committer': {'email': release_source.BOT}},
        )
        for mutation in valid_cases:
            with self.subTest(valid=mutation):
                with (patch.object(release_source, 'generated', return_value=('version', {'Cargo.toml': b'version'})),
                      patch.object(release_source, 'expected_tree', return_value='tree'),
                      patch.object(release_context, 'git', return_value='base-tree'),
                      patch.object(hourly, 'api', side_effect=[{'sha': 'tree'}, {'sha': source}, proof | mutation]) as api):
                    self.assertEqual(hourly.signed_source('core', base, '20261118020000', {}), source)
                    self.assertEqual(set(api.call_args_list[1].args[2]), {'message', 'parents', 'tree'})

        invalid_cases = (
            ({'verification': {'verified': False, 'reason': 'unsigned'}},
             ('mismatches=verification', 'verified=False', "reason='unsigned'")),
            ({'verification': {'verified': True, 'reason': 'expired_key'}},
             ('mismatches=verification', 'verified=True', "reason='expired_key'")),
            ({'verification': None},
             ('mismatches=verification', 'verified=None', 'reason=None')),
            ({'sha': 'c' * 40}, ('mismatches=sha',)),
            ({'tree': {'sha': 'other'}}, ('mismatches=tree',)),
            ({'message': 'other'}, ('mismatches=message',)),
            ({'parents': []}, ('mismatches=parents',)),
            ({'committer': {'email': 'other@example.invalid', 'name': 'Other'}},
             ('mismatches=committer', "committer_email='other@example.invalid'", "committer_name='Other'")),
            ({'committer': {'email': 'noreply@github.com', 'name': 'NotGitHub'}},
             ('mismatches=committer', "committer_email='noreply@github.com'", "committer_name='NotGitHub'")),
            ({'committer': {'email': 'noreply@github.com', 'name': ''}},
             ('mismatches=committer', "committer_email='noreply@github.com'", "committer_name=''")),
            ({'author': {'email': 'other@example.invalid'}},
             ('mismatches=author', "author_email='other@example.invalid'",
              "committer_email='noreply@github.com'", "committer_name='GitHub'")),
            ({'author': {'email': 'other@example.invalid'}, 'committer': {'email': release_source.BOT}},
             ('mismatches=author', "author_email='other@example.invalid'",
              f'committer_email={release_source.BOT!r}')),
        )
        for mutation, expected_fragments in invalid_cases:
            with self.subTest(invalid=mutation):
                with (patch.object(release_source, 'generated', return_value=('version', {'Cargo.toml': b'version'})),
                      patch.object(release_source, 'expected_tree', return_value='tree'),
                      patch.object(release_context, 'git', return_value='base-tree'),
                      patch.object(hourly, 'api', side_effect=[{'sha': 'tree'}, {'sha': source}, proof | mutation]) as api):
                    with self.assertRaises(ValueError) as caught:
                        hourly.signed_source('core', base, '20261118020000', {})
                    detail = str(caught.exception)
                    self.assertIn('refusing to tag an unverified or unexpected release commit', detail)
                    for fragment in expected_fragments:
                        self.assertIn(fragment, detail)
                    self.assertIn('verified=', detail)
                    self.assertIn('reason=', detail)
                    self.assertIn('author_email=', detail)
                    self.assertIn('committer_email=', detail)
                    self.assertIn('committer_name=', detail)
                    self.assertEqual(set(api.call_args_list[1].args[2]), {'message', 'parents', 'tree'})

    def test_tag_write_uses_release_app_and_reconciles_a_lost_reply_once(self):
        base, source = 'a' * 40, 'b' * 40
        tag = 'core-v0.0.1-hourly.20261118020000'
        with (patch.object(release_source, 'hourly_version', return_value='0.0.1-hourly.20261118020000'),
              patch.object(hourly, 'tag_commit', side_effect=[None, source]),
              patch.object(hourly, 'pending_attempt', return_value=None),
              patch.object(hourly, 'signed_source', return_value=source),
              patch.object(release_source, 'verify', return_value=(base, '20261118020000')),
              patch.object(release_context, 'git'),
              patch.object(hourly, 'api', side_effect=ValueError('lost response')) as api,
              patch.object(hourly, 'release_run_after_tag', return_value=[{'html_url': 'ok'}])):
            result = hourly.reconcile_app('core', base, '20261118020000', {}, None)
        api.assert_called_once_with('git/refs', 'POST', {'ref': 'refs/tags/' + tag, 'sha': source}, release_app=True)
        self.assertEqual(result['runs'], ['ok'])

    def test_tag_creation_reuses_a_triggered_run_and_dispatches_once_only_when_missing(self):
        base = 'a' * 40
        source = 's' * 40
        batch = '20261118020000'
        run = {'html_url': 'https://example.invalid/core', 'status': 'queued', 'head_sha': source,
               'head_branch': 'core-v0.0.1-hourly.' + batch, 'repository': {'full_name': hourly.REPO},
               'display_title': 'core / publish'}

        def run_reconcile(wait_result, ensure=None):
            with (patch.object(release_source, 'hourly_version', return_value='0.0.1-hourly.' + batch),
                  patch.object(hourly, 'tag_commit', side_effect=[None, source]),
                  patch.object(hourly, 'pending_attempt', return_value=None),
                  patch.object(hourly, 'signed_source', return_value=source),
                  patch.object(release_source, 'verify', return_value=(base, batch)),
                  patch.object(release_context, 'git'),
                  patch.object(hourly, 'api'),
                  patch.object(hourly, 'release_run_after_tag', return_value=wait_result),
                  patch.object(hourly, 'ensure_release_run', side_effect=ensure) as dispatch):
                result = hourly.reconcile_app('core', base, batch, {}, None)
            return result, dispatch

        result, dispatch = run_reconcile([run])
        dispatch.assert_not_called()
        self.assertEqual(result['runs'], [run['html_url']])

        with (patch.object(hourly, 'release_runs', side_effect=[[], [run]]),
              patch.object(hourly.time, 'sleep') as sleep):
            self.assertEqual(hourly.release_run_after_tag('core', run['head_branch'], source), [run])
        sleep.assert_called_once_with(5)

        with (patch.object(hourly, 'release_runs', return_value=[]),
              patch.object(hourly.time, 'sleep') as sleep):
            self.assertEqual(hourly.release_run_after_tag('core', run['head_branch'], source), [])
        self.assertEqual(sleep.call_count, 18)

        with (patch.object(release_source, 'hourly_version', return_value='0.0.1-hourly.' + batch),
              patch.object(hourly, 'tag_commit', side_effect=[None, source]),
              patch.object(hourly, 'pending_attempt', return_value=None),
              patch.object(hourly, 'signed_source', return_value=source),
              patch.object(release_source, 'verify', return_value=(base, batch)),
              patch.object(release_context, 'git'),
              patch.object(hourly, 'release_run_after_tag', return_value=[]),
              patch.object(hourly, 'release_runs', side_effect=[[], [run]]),
              patch.object(hourly, 'api', return_value=None) as api,
              patch.object(hourly.time, 'sleep')):
            result = hourly.reconcile_app('core', base, batch, {}, None)
        self.assertEqual(api.call_count, 2)
        api.assert_called_with('actions/workflows/release-core.yml/dispatches', 'POST',
                                    {'ref': 'core-v0.0.1-hourly.' + batch,
                                     'inputs': {'tag': 'core-v0.0.1-hourly.' + batch, 'publish': 'true'}})
        self.assertEqual(result['runs'], [run['html_url']])

    def test_client_cutoff_follows_los_angeles_and_uses_the_scheduled_hour(self):
        for created, expected in (
            ('2026-11-18T02:00:00Z', '2026-11-18T02:00:00+00:00'),
            ('2026-11-18T03:19:00Z', '2026-11-18T02:00:00+00:00'),
            ('2026-07-18T01:06:00Z', '2026-07-18T01:00:00+00:00'),
        ):
            with self.subTest(created=created):
                self.assertEqual(hourly.client_cutoff(datetime.fromisoformat(created)).isoformat(), expected)

    def test_client_snapshot_uses_only_core_manifests_completed_by_the_cutoff(self):
        cutoff = datetime.fromisoformat('2026-11-18T02:00:00Z')
        def record(app, batch, created_at, draft=False):
            return {'tag_name': f'{app}-v0.0.1-hourly.{batch}', 'draft': draft,
                    'assets': [{'name': 'release.json', 'created_at': created_at}]}

        records = [
            record('core', '20261118020000', '2026-11-18T02:18:00Z'),
            record('core', '20261118010000', '2026-11-18T01:42:00Z', draft=True),
            record('core', '20261118000000', '2026-11-18T01:20:00Z'),
            record('app', '20261118020000', '2026-11-18T02:12:00Z'),
            record('www', '20261118010000', '2026-11-18T01:42:00Z'),
        ]
        with patch.object(hourly, 'gitless_gh', return_value=json.dumps([records])):
            self.assertEqual(hourly.latest_release_tags(('core', *hourly.CLIENT_APPS), core_cutoff=cutoff),
                             {'core': records[2]['tag_name'], 'app': records[3]['tag_name']})

    def test_daily_catchup_cannot_publish_from_before_the_signing_gates(self):
        cutoff = datetime.fromisoformat('2026-11-18T02:00:00Z')
        base = 'a' * 40
        repo = {'full_name': hourly.REPO}
        run = dict(head_sha=base, head_branch='main', path='.github/workflows/ci.yml',
                   repository=repo, head_repository=repo, updated_at=cutoff.isoformat())
        workflows = '\n'.join('.github/workflows/' + name for name in release_format.WORKFLOWS.values())
        with (patch.object(hourly, 'api', return_value={'workflow_runs': [run]}),
              patch.object(release_context, 'git', side_effect=[base, workflows]),
              patch.object(release_context, 'blob', return_value=b'COORDINATOR_SCHEMA = 2')):
            self.assertIsNone(hourly.green_main(cutoff))

    def test_legacy_tag_without_a_run_is_not_dispatched(self):
        tag = 'mobile-v0.0.1-hourly.20261118020000'
        with (patch.object(release_context, 'git', side_effect=[tag, 'a' * 40]),
              patch.object(release_source, 'verify', return_value=('b' * 40, '20261118020000')),
              patch.object(hourly, 'is_ancestor', return_value=True),
              patch.object(hourly, 'input_digest', return_value='same'),
              patch.object(hourly, 'release_runs', return_value=[]),
              patch.object(release_context, 'blob', return_value=b'COORDINATOR_SCHEMA = 2'),
              patch.object(hourly, 'ensure_release_run') as dispatch):
            self.assertIsNone(hourly.pending_attempt('mobile', 'c' * 40, '20261119020000', {}))
            dispatch.assert_not_called()

    def test_daily_rerun_recovers_source_from_generated_tags_and_rejects_stale_batches(self):
        cutoff = datetime.fromisoformat('2026-11-18T02:00:00Z')
        base = release_context.git('rev-parse', 'HEAD')
        release_context.git('update-ref', 'refs/remotes/origin/main', base)
        with patch.object(hourly, 'green_main') as green:
            for batch in ('20261118020000', '20261119020000'):
                tree = release_source.expected_tree('mobile', base, batch)
                identity = dict(os.environ, GIT_AUTHOR_EMAIL=release_source.BOT, GIT_COMMITTER_EMAIL=release_source.BOT)
                source = release_context.git('commit-tree', tree, '-p', base, '-m',
                                             f'chore(release): mobile hourly {batch}', env=identity)
                version = release_source.hourly_version('mobile', base, batch)
                tag = f'mobile-v{version}'
                release_context.git('tag', tag, source)
                self.addCleanup(release_context.git, 'tag', '-d', tag)
                if batch == '20261118020000':
                    self.assertEqual(hourly.client_source(cutoff, batch), base)
                    with patch.object(hourly, 'supports_release_gates', return_value=False):
                        self.assertIsNone(hourly.client_source(cutoff, batch))
            self.assertIsNone(hourly.client_source(cutoff, '20261118020000'))
        green.assert_not_called()

    def test_older_client_run_cannot_publish_after_a_newer_schedule_without_tags(self):
        cases = (
            ('schedule', '2026-11-18T02:07:00Z', 'schedule', '2026-11-19T02:04:00Z'),
            ('schedule', '2026-12-05T03:05:00Z', 'workflow_dispatch', '2026-12-05T03:01:00Z'),
            ('schedule', '2026-12-05T02:08:00Z', 'workflow_dispatch', '2026-12-05T02:05:00Z'),
            ('workflow_dispatch', '2026-12-05T06:05:00Z', 'workflow_dispatch', '2026-12-05T06:40:00Z'),
            ('workflow_dispatch', '2026-12-05T06:05:00Z', 'schedule', '2026-12-06T02:04:00Z'),
        )
        for run_event, run_created, newer_event, newer_created in cases:
            with self.subTest(run_event=run_event, run_created=run_created, newer_event=newer_event, newer_created=newer_created):
                original = {'created_at': run_created, 'workflow_id': 99}
                latest = {'workflow_runs': [{'event': newer_event, 'created_at': newer_created}]}
                with (patch.dict(os.environ, {'GITHUB_EVENT_NAME': run_event, 'GITHUB_RUN_ID': '7'}),
                      patch.object(hourly, 'require_coordinator_context'),
                      patch.object(hourly, 'api', side_effect=[original, latest]),
                      patch.object(release_context, 'git') as git):
                    with patch('sys.stdout', new_callable=StringIO) as log:
                        self.assertEqual(hourly.run_clients(), {})
                        self.assertIn('superseded', log.getvalue())
                git.assert_not_called()

    def test_hourly_wakeup_reuses_the_daily_cutoff_and_does_not_republish(self):
        created = '2026-12-05T06:05:00Z'
        self.assertEqual(hourly.client_batch_cutoff(datetime.fromisoformat(created), 'workflow_run'),
                         datetime.fromisoformat('2026-12-05T02:00:00Z'))
        for conclusion in ['success', 'failure']:
            previous = dict(id=9, event='schedule', created_at='2026-12-05T02:03:00Z', conclusion=conclusion)
            run = dict(created_at=created, workflow_id=99)
            with (patch.dict(os.environ, {'GITHUB_EVENT_NAME': 'workflow_run', 'GITHUB_RUN_ID': '10'}),
                  patch.object(hourly, 'require_coordinator_context'),
                  patch.object(hourly, 'api', side_effect=[run, {'workflow_runs': [previous]}]),
                  patch.object(release_context, 'git', side_effect=RuntimeError('reconcile now')) as git):
                if conclusion == 'success':
                    self.assertEqual(hourly.run_clients(), {})
                    git.assert_not_called()
                else:
                    with self.assertRaisesRegex(RuntimeError, 'reconcile now'):
                        hourly.run_clients()

    def test_manual_client_dispatch_uses_dispatch_utc_hour_and_recovers_recorded_core_pin(self):
        from tests.release.support import pin

        with (patch.dict(os.environ, {'GITHUB_EVENT_NAME': 'pull_request', 'GITHUB_RUN_ID': '8'}),
              patch.object(hourly, 'require_coordinator_context')):
            with self.assertRaisesRegex(ValueError, 'unexpected client coordinator trigger'):
                hourly.run_clients()

        base = 'a' * 40
        created = '2026-12-05T06:15:30Z'
        cutoff = datetime.fromisoformat(created)
        version = '0.0.1-hourly.20261205061530'
        core = pin('core', value='0.0.1-hourly.20261205050000')
        app_pin = pin('app', value=version)
        cli_pin = pin('cli', value=version)
        publications = {item['tag']: item for item in (core, app_pin, cli_pin)}
        newest = {'core': core['tag']}

        def api(path, *, missing=False):
            if path == 'actions/runs/9':
                return {'created_at': created, 'workflow_id': 99}
            if path == 'actions/workflows/99/runs?branch=main&per_page=100':
                return {'workflow_runs': [
                    {'event': 'workflow_dispatch', 'created_at': created},
                    {'event': 'schedule', 'created_at': '2026-12-05T02:05:00Z'},
                ]}
            self.assertTrue(missing)
            return {'draft': False, 'assets': [{'name': 'release.json'}]}

        def reconcile(app, source, batch, pins, previous):
            self.assertEqual((source, batch), (base, '20261205061530'))
            expected = {'core': core, 'app': app_pin} if app == 'cli' else {'cli': cli_pin} if app == 'desktop' else {}
            self.assertEqual(pins, expected)
            return {'status': 'dispatched', 'tag': f'{app}-v{version}'}

        with (patch.dict(os.environ, {'GH_TOKEN': 'offline', 'RELEASE_TAG_TOKEN': 'offline', 'GITHUB_REPOSITORY': hourly.REPO,
                                     'GITHUB_REF': 'refs/heads/main', 'GITHUB_EVENT_NAME': 'workflow_dispatch',
                                     'GITHUB_RUN_ID': '9'}),
              patch.object(hourly, 'api', side_effect=api),
              patch.object(release_context, 'git'),
              patch.object(hourly, 'green_main', return_value=base) as green,
              patch.object(hourly, 'latest_release_tags', return_value=newest) as latest,
              patch.object(hourly, 'published_pin', side_effect=lambda tag: publications.get(tag, {})),
              patch.object(hourly, 'reconcile_app', side_effect=reconcile),
              patch.object(hourly, 'tag_commit', return_value=base),
              patch.object(hourly, 'release_runs', return_value=[{'status': 'completed', 'conclusion': 'success',
                                                                  'html_url': 'https://example.invalid/ok'}]),
              patch.object(hourly.time, 'sleep'),
              patch('sys.stdout', new_callable=StringIO)):
            result = hourly.run_clients()
        self.assertEqual({app: outcome['status'] for app, outcome in result.items()},
                         {app: 'released' for app in ('app', 'cli', 'desktop', 'mobile')})
        green.assert_called_once_with(cutoff)
        latest.assert_called_once_with(('core', 'app', 'cli', 'desktop', 'mobile'), core_cutoff=cutoff)

        # Same-hour recovery after a newer Core publishes mid-hour preserves the existing CLI tag's Core pin.
        real_base = release_context.git('rev-parse', 'HEAD')
        batch = '20261205061530'
        older_core = pin('core', value='0.0.1-hourly.20261205050000')
        newer_core = pin('core', value='0.0.1-hourly.20261205060000')
        tree = release_source.expected_tree('cli', real_base, batch, {'core': older_core, 'app': app_pin})
        identity = dict(os.environ, GIT_AUTHOR_EMAIL=release_source.BOT, GIT_COMMITTER_EMAIL=release_source.BOT)
        cli_source = release_context.git('commit-tree', tree, '-p', real_base, '-m',
                                         f'chore(release): cli hourly {batch}', env=identity)
        cli_tag = f'cli-v{release_source.hourly_version("cli", real_base, batch)}'
        release_context.git('tag', cli_tag, cli_source)
        self.addCleanup(release_context.git, 'tag', '-d', cli_tag)
        with patch.object(hourly, 'published_pin', side_effect=lambda tag: {older_core['tag']: older_core, newer_core['tag']: newer_core}[tag]):
            self.assertEqual(hourly.client_core_pin(batch, real_base, {'core': newer_core['tag']}), older_core)

    def test_client_batch_waits_for_exact_manifests_and_preserves_unrelated_releases(self):
        from tests.release.support import pin

        base = 'a' * 40
        cutoff = datetime.fromisoformat('2026-11-18T02:00:00Z')
        version = '0.0.1-hourly.20261118020000'
        core = pin('core', value='0.0.1-hourly.20261118010000')
        app_pin = pin('app', value=version)
        for failed_app in (None, 'app', 'cli'):
            with self.subTest(failed_app=failed_app):
                cli_pin = pin('cli', value='0.0.1-hourly.20261117020000' if failed_app == 'cli' else version)
                newest = {'core': core['tag']}
                if failed_app == 'cli':
                    newest['cli'] = cli_pin['tag']
                # A queued release may already have a public GitHub Release without its final manifest.
                attempts = {}
                started = []

                def observe(app, tag, source):
                    self.assertEqual(tag, newest.get(app, f'{app}-v{version}'))
                    self.assertEqual(source, base)
                    attempts[app] = attempts.get(app, 0) + 1
                    return [{'status': 'completed' if attempts[app] > 1 else 'in_progress',
                             'conclusion': 'failure' if app == failed_app else 'success',
                             'html_url': 'https://example.invalid/' + app}]

                def api(path, *, missing=False):
                    if path == 'actions/runs/7':
                        return {'created_at': '2026-11-18T02:07:00Z', 'workflow_id': 99}
                    if path == 'actions/workflows/99/runs?branch=main&per_page=100':
                        return {'workflow_runs': [{'event': 'schedule', 'created_at': '2026-11-18T02:07:00Z'}]}
                    tag = path.removeprefix('releases/tags/')
                    app = release_format.parse_tag(tag)[0]
                    self.assertTrue(missing)
                    complete = attempts[app] > 1 and not (failed_app == 'app' and app == 'app')
                    return {'draft': False, 'assets': [{'name': 'release.json'}] if complete else []}

                def reconcile(app, source, batch, pins, previous):
                    self.assertEqual((source, batch, previous), (base, '20261118020000', newest.get(app)))
                    expected = {'core': core, 'app': app_pin} if app == 'cli' else {'cli': cli_pin} if app == 'desktop' else {}
                    self.assertEqual(pins, expected)
                    if previous:
                        return {'status': 'unchanged', 'tag': previous}
                    started.append(app)
                    return {'status': 'dispatched', 'tag': f'{app}-v{version}'}

                publications = {item['tag']: item for item in (core, app_pin, cli_pin)}
                with (patch.dict(os.environ, {'GH_TOKEN': 'offline', 'RELEASE_TAG_TOKEN': 'offline', 'GITHUB_REPOSITORY': hourly.REPO,
                                             'GITHUB_REF': 'refs/heads/main', 'GITHUB_EVENT_NAME': 'schedule',
                                             'GITHUB_RUN_ID': '7'}),
                      patch.object(hourly, 'api', side_effect=api),
                      patch.object(release_context, 'git'),
                      patch.object(hourly, 'green_main', return_value=base) as green,
                      patch.object(hourly, 'latest_release_tags', return_value=newest) as latest,
                      patch.object(hourly, 'published_pin', side_effect=lambda tag: publications.get(tag, {})),
                      patch.object(hourly, 'reconcile_app', side_effect=reconcile),
                      patch.object(hourly, 'tag_commit', return_value=base),
                      patch.object(hourly, 'release_runs', side_effect=observe),
                      patch.object(hourly.time, 'sleep'),
                      patch('sys.stdout', new_callable=StringIO) as logs):
                    if failed_app:
                        with self.assertRaisesRegex(ValueError, 'did not complete'):
                            hourly.run_clients()
                        self.assertIn('"mobile": {"status": "released"', logs.getvalue())
                        self.assertIn(f'"{failed_app}": {{"status": "failed"', logs.getvalue())
                    else:
                        result = hourly.run_clients()
                        self.assertEqual({app: outcome['status'] for app, outcome in result.items()},
                                         {app: 'released' for app in ('app', 'cli', 'desktop', 'mobile')})
                green.assert_called_once_with(cutoff)
                latest.assert_called_once_with(('core', 'app', 'cli', 'desktop', 'mobile'), core_cutoff=cutoff)
                consumers = {None: ['cli', 'desktop'], 'app': [], 'cli': ['desktop']}
                self.assertEqual(started, ['app', 'mobile', *consumers[failed_app]])

    def test_client_retry_observes_the_existing_daily_tag_and_never_replaces_it(self):
        base = release_context.git('rev-parse', 'HEAD')
        batch = '20261118020000'
        version = release_source.hourly_version('app', base, batch)
        tag = f'app-v{version}'
        source = 'b' * 40
        with (patch.object(hourly, 'tag_commit', return_value=source),
              patch.object(release_source, 'verify', return_value=(base, batch)),
              patch.object(hourly, 'reconcile') as write,
              patch.object(hourly, 'release_runs',
                           return_value=[{'html_url': 'https://example.invalid/app'}]) as runs):
            result = hourly.reconcile_app('app', base, batch, {}, None)
        self.assertEqual(result, {'status': 'dispatched', 'tag': tag, 'runs': ['https://example.invalid/app']})
        runs.assert_called_once_with('app', tag, source)
        write.assert_not_called()

    def assert_changed_inputs(self, path, affected):
        base = release_context.git('rev-parse', 'HEAD')
        with tempfile.TemporaryDirectory() as temporary:
            env = dict(os.environ, GIT_INDEX_FILE=str(Path(temporary) / 'index'))
            release_context.git('read-tree', base, env=env)
            oid = release_context.git('hash-object', '-w', '--stdin', data=release_context.blob(base, path) + b'\n# input fixture\n')
            release_context.git('update-index', '--cacheinfo', '100644', oid, path, env=env)
            tree = release_context.git('write-tree', env=env)
            author = dict(os.environ, GIT_AUTHOR_NAME='release-fixture', GIT_COMMITTER_NAME='release-fixture',
                          GIT_AUTHOR_EMAIL=release_source.BOT, GIT_COMMITTER_EMAIL=release_source.BOT)
            changed = release_context.git('commit-tree', tree, '-p', base, '-m', 'Release input fixture', env=author)
            for app in release_format.APPS:
                self.assertEqual(hourly.input_digest(app, base) != hourly.input_digest(app, changed), app in affected, app)

    def test_npm_bootstrap_ignores_unrelated_release_channels(self):
        choose = runpy.run_path(str(release_context.ROOT / 'scripts/verify-node.py'))['_npm_cli_candidate']
        registry = {'versions': {'0.0.1-nightly.20261112.1': {}, '0.0.1-rc.1': {}}}
        records = [[{'tag_name': 'cli-v0.0.1-nightly.20261112.1', 'draft': False, 'assets': []},
                    {'tag_name': 'cli-v0.0.1', 'draft': False, 'prerelease': False, 'assets': [{'name': 'release.json'}]},
                    {'tag_name': 'cli-v0.0.1-hourly.20261114090000', 'draft': False, 'prerelease': True, 'assets': []}]]
        self.assertIsNone(choose(registry, records))

    def test_npm_baseline_selects_completed_registry_intersection(self):
        choose = runpy.run_path(str(release_context.ROOT / 'scripts/verify-node.py'))['_npm_cli_candidate']
        old, new = '0.0.1-hourly.20261114080000', '0.0.1-hourly.20261114090000'
        registry = {'versions': {old: {}, '0.0.1-nightly.20261112.1': {}}}
        completed = lambda value: {'tag_name': 'cli-v' + value, 'draft': False, 'prerelease': True,
                                   'assets': [{'name': 'release.json'}]}
        self.assertEqual(choose(registry, [[completed(new), completed(old)]]), (old, 'cli-v' + old))
        incomplete = completed(old) | {'assets': []}
        with self.assertRaisesRegex(AssertionError, 'pending or draft'):
            choose(registry, [[incomplete]])

    def test_running_release_is_not_rebuilt_on_the_next_hour(self):
        def git(*args, **kwargs):
            return 'core-v0.0.1-hourly.20261114080000' if args[:2] == ('tag', '--list') else 'a' * 40
        with patch.object(release_context, 'git', side_effect=git), patch.object(release_source, 'verify', return_value=('b' * 40, '20261114080000')), \
                patch.object(hourly, 'is_ancestor', return_value=True), \
                patch.object(hourly, 'input_digest', return_value='same-inputs'), \
                patch.object(hourly, 'release_runs', return_value=[{'status': 'in_progress', 'conclusion': None}]):
            self.assertEqual(hourly.pending_attempt('core', 'c' * 40, '20261114090000', {}),
                             {'status': 'in_progress', 'tag': 'core-v0.0.1-hourly.20261114080000'})

    def test_repeated_failed_source_stops_rebuilding(self):
        for count, expected in ((1, None), (2, 'failed_source_requires_fix')):
            tags = '\n'.join('core-v0.0.1-hourly.202611140' + str(8 - index) + '0000' for index in range(count))
            def git(*args, **kwargs):
                return tags if args[:2] == ('tag', '--list') else 'a' * 40
            with patch.object(release_context, 'git', side_effect=git), patch.object(release_source, 'verify', return_value=('b' * 40, '20261114080000')), \
                    patch.object(hourly, 'is_ancestor', return_value=True), \
                    patch.object(hourly, 'input_digest', return_value='same-inputs'), \
                    patch.object(hourly, 'release_runs', return_value=[{'status': 'completed', 'conclusion': 'failure'}]):
                state = hourly.pending_attempt('core', 'c' * 40, '20261114090000', {})
                self.assertEqual(state['status'] if state else None, expected)

    def test_website_change_releases_only_website(self):
        base = release_context.git('rev-parse', 'HEAD')
        with tempfile.TemporaryDirectory() as temporary:
            env = dict(os.environ, GIT_INDEX_FILE=str(Path(temporary) / 'index'))
            release_context.git('read-tree', base, env=env)
            path = 'apps/www/package.json'
            source = json.loads(release_context.blob(base, path))
            source['description'] = 'Independent Website build input fixture'
            oid = release_context.git('hash-object', '-w', '--stdin', data=json.dumps(source).encode())
            release_context.git('update-index', '--cacheinfo', '100644', oid, path, env=env)
            tree = release_context.git('write-tree', env=env)
            author = dict(os.environ, GIT_AUTHOR_NAME='release-fixture', GIT_COMMITTER_NAME='release-fixture',
                          GIT_AUTHOR_EMAIL=release_source.BOT, GIT_COMMITTER_EMAIL=release_source.BOT)
            changed = release_context.git('commit-tree', tree, '-p', base, '-m', 'Website input fixture', env=author)
            for app in release_format.APPS:
                self.assertEqual(hourly.input_digest(app, base) == hourly.input_digest(app, changed), app != 'www', app)

    def test_hourly_source_rejects_an_unrelated_change(self):
        base = release_context.git('rev-parse', 'HEAD')
        tree = release_source.expected_tree('core', base, '20261114090000')
        identity = dict(os.environ, GIT_AUTHOR_EMAIL=release_source.BOT, GIT_COMMITTER_EMAIL=release_source.BOT,
                        GIT_AUTHOR_NAME='github-actions[bot]', GIT_COMMITTER_NAME='github-actions[bot]')
        source = release_context.git('commit-tree', tree, '-p', base, '-m', 'chore(release): core hourly 20261114090000', env=identity)
        self.assertEqual(release_source.verify(source, 'core'), (base, '20261114090000'))
        with tempfile.TemporaryDirectory() as temporary:
            env = dict(identity, GIT_INDEX_FILE=str(Path(temporary) / 'index'))
            release_context.git('read-tree', tree, env=env)
            oid = release_context.git('hash-object', '-w', '--stdin', data=b'unrelated modification')
            release_context.git('update-index', '--cacheinfo', '100644', oid, 'README.md', env=env)
            bad_tree = release_context.git('write-tree', env=env)
            bad = release_context.git('commit-tree', bad_tree, '-p', base, '-m', 'chore(release): core hourly 20261114090000', env=identity)
            with self.assertRaisesRegex(ValueError, 'exact selected version'):
                release_source.verify(bad, 'core')

    def test_cli_composes_and_runs_different_component_versions(self):
        own_version = '0.0.1-hourly.20261114090000'
        cli_source, core_source, app_source = 'a' * 40, 'b' * 40, 'c' * 40
        target = 'x86_64-unknown-linux-gnu'
        own = dict(app='cli', version=own_version, tag='cli-v' + own_version, source_commit=cli_source, channel='hourly')
        def pin(app, value, source):
            return dict(tag=f'{app}-v{value}', version=value, source_commit=source, manifest_sha256='d' * 64)
        pins = {'core': pin('core', '2.3.4', core_source), 'app': pin('app', '3.4.5-rc.2', app_source)}
        original_run = release_context.run
        def boundary(*args, **kwargs):
            if args[0] == 'git':
                if args[1:] == ('status', '--porcelain'):
                    return ''
                if args[1:] == ('rev-parse', 'HEAD'):
                    return cli_source
            return original_run(*args, **kwargs)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            native = root / 'native'
            native.mkdir()
            binary = native / 'vibeface'
            binary.write_text('#!/bin/sh\nprintf "vibeface ' + own_version + '\\n"\n')
            binary.chmod(0o755)
            release_archive.write_json(native / 'NATIVE-INFO.json', dict(schema=1, target=target, version=own_version,
                source_commit=cli_source, data_epoch=1, files=release_archive.files(native)))
            archives = {}
            for app, dependency in pins.items():
                directory = root / app
                directory.mkdir()
                if app == 'core':
                    core = directory / 'vibeface-core'
                    core.write_text('#!/bin/sh\nprintf "vibeface-core 2.3.4\\n"\n')
                    core.chmod(0o755)
                else:
                    (directory / 'web').mkdir()
                    for name in release_assembly.node_web_files():
                        (directory / 'web' / name).write_text('<html>App 3.4.5-rc.2</html>')
                component = {key: dependency[key] for key in ('tag', 'version', 'source_commit')}
                component |= dict(app=app, schema=1, target=target if app == 'core' else None,
                                  channel=release_format.version(dependency['version']), files=release_archive.files(directory))
                if app == 'core':
                    component['data_epoch'] = 1
                release_archive.write_json(directory / 'COMPONENT-INFO.json', component)
                archive = root / (app + '.tar.gz')
                release_archive.public_archive(directory, archive)
                archives[app] = archive
            with patch.object(release_context, 'identity', return_value=own), patch.object(release_context, 'dependencies', return_value=pins), \
                    patch.object(release_context, 'read_version', return_value=own_version), patch.object(release_context, 'run', side_effect=boundary):
                release_assembly.compose_offline(target, native, archives['app'], root / 'output', archives['core'])
                manifest = release_inventory.verify_manifest(root / 'output', own)
                package = release_archive.unpack(root / 'output' / f'vibeface-{own_version}-{target}.tar.gz', root / 'extracted')
                build = release_archive.verify_bundle(package, target, manifest)
                self.assertEqual(build['core_version'], '2.3.4')
                self.assertEqual(build['app_source_commit'], app_source)
                self.assertEqual(subprocess.check_output([str(package / 'vibeface-core'), '--version'], text=True).strip(), 'vibeface-core 2.3.4')
                self.assertEqual((package / 'web/index.html').read_text(), '<html>App 3.4.5-rc.2</html>')
                self.assertEqual((package / 'RUNTIME-REQUIREMENTS.md').read_bytes(), release_archive.RUNTIME_REQUIREMENTS.encode('utf-8'))
                foreign = copy.deepcopy(manifest)
                foreign['dependencies']['app']['source_commit'] = 'e' * 40
                with self.assertRaisesRegex(ValueError, 'dependency differs'):
                    release_archive.verify_bundle(package, target, foreign)
                (package / 'vibeface-core').write_text('modified bytes')
                with self.assertRaisesRegex(ValueError, 'sealed file'):
                    release_archive.verify_bundle(package, target, manifest)


if __name__ == '__main__':
    unittest.main()
