"""Offline release tests. No Apple accounts, signing credentials or uploads."""
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import mobile_test
import testflight as tf


class MobileTest(unittest.TestCase):
    def test_source(self):
        env = dict(GITHUB_REPOSITORY='leaperone/vibeface', GITHUB_REF='refs/heads/main',
                   GITHUB_EVENT_NAME='workflow_dispatch', GITHUB_SHA='a' * 40, GITHUB_RUN_ATTEMPT='1',
                   GITHUB_WORKFLOW_REF='leaperone/vibeface/.github/workflows/release-mobile-test.yml@refs/heads/main')
        mobile_test.trusted_source(env, 'a' * 40)
        for key in env:
            with self.subTest(key=key), self.assertRaises(ValueError):
                mobile_test.trusted_source(dict(env, **{key: 'other'}), 'a' * 40)

    def test_versions(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'app.json'
            path.write_text('{"expo":{"ios":{},"android":{},"version":"0.0.1"}}')
            mobile_test.set_number(path, 'ios', '27')
            mobile_test.set_number(path, 'android', '61543200')
            self.assertEqual(json.loads(path.read_text())['expo'],
                             dict(ios={'buildNumber': '27'}, android={'versionCode': 61543200}, version='0.0.1'))
            for platform, number in [('ios', '0'), ('ios', '10000'), ('android', '17'), ('android', '2147483648')]:
                with self.assertRaises(ValueError):
                    mobile_test.set_number(path, platform, number)

    def test_receipt(self):
        with tempfile.TemporaryDirectory() as directory:
            ipa = Path(directory) / 'test.ipa'
            ipa.write_bytes(b'example')
            receipt = dict(source_sha='a' * 40, bundle_identifier=tf.APP_BUNDLE_ID,
                           bundle_short_version='0.0.1', build_number='27', artifact=ipa.name,
                           share_extension=dict(build_number='27', bundle_identifier=tf.APP_BUNDLE_ID + '.share'),
                           signed=True, testflight_eligible=True, distribution_method='app-store-connect',
                           sha256=hashlib.sha256(ipa.read_bytes()).hexdigest())
            tf.verify_receipt(ipa, receipt, '0.0.1', '27', 'a' * 40)
            for key in ('source_sha', 'bundle_identifier', 'build_number', 'signed', 'testflight_eligible', 'sha256'):
                with self.assertRaises(ValueError):
                    tf.verify_receipt(ipa, receipt | {key: False}, '0.0.1', '27', 'a' * 40)

    def test_group_scope(self):
        app = dict(id='app', attributes={'bundleId': tf.APP_BUNDLE_ID})
        group = dict(id='internal', attributes={'isInternalGroup': True})
        with patch.dict('os.environ', TESTFLIGHT_INTERNAL_GROUP_ID=''):
            for groups in [[], [group, group], [dict(id='external', attributes={'isInternalGroup': False})]]:
                with patch.object(tf, 'rows', side_effect=[[app], groups]), self.assertRaises(ValueError):
                    tf.destination()
            with patch.object(tf, 'rows', side_effect=[[app], [group]]):
                self.assertEqual(tf.destination(), ('app', 'internal'))

    def test_delivery(self):
        valid = dict(id='id', attributes=dict(processingState='VALID', version='27'))
        pending = dict(id='id', attributes=dict(processingState='PROCESSING', version='27'))
        with patch.object(tf.time, 'sleep'), patch.object(tf, 'asc') as asc, \
                patch.object(tf, 'find_build', side_effect=[None, None, pending, valid, valid, valid]), \
                patch.object(tf, 'next_build', return_value='27'), \
                patch.object(tf, 'member', side_effect=[False, False, True]), \
                patch.object(tf, 'internal_state', return_value='IN_BETA_TESTING'):
            asc.side_effect = [{}, RuntimeError('lost response')]
            tf.deliver('app', 'group', '0.0.1', '27', 'test.ipa', attempts=5)
            self.assertEqual([call.args[:2] for call in asc.call_args_list],
                             [('builds', 'upload'), ('builds', 'add-groups')])
            self.assertEqual(asc.call_args.args[2:], ('--build-id', 'id', '--group', 'group'))
        with patch.object(tf, 'asc') as asc, patch.object(tf, 'find_build', return_value=valid):
            with self.assertRaises(ValueError):
                tf.deliver('app', 'group', '0.0.1', '27', 'test.ipa')
            asc.assert_not_called()
        with patch.object(tf, 'asc') as asc, patch.object(tf, 'find_build', return_value=valid), \
                patch.object(tf, 'internal_state', return_value='IN_BETA_TESTING'), \
                patch.object(tf, 'member', return_value=False):
            with self.assertRaisesRegex(ValueError, 'unconfirmed'):
                tf.deliver('app', 'group', '0.0.1', '27', None, observe=True, attempts=1)
            asc.assert_not_called()

    def test_resume_only_assigns_an_existing_valid_build(self):
        valid = dict(id='exact', attributes=dict(processingState='VALID', version='27'))
        with patch.object(tf, 'asc') as asc, patch.object(tf, 'find_build', return_value=valid), \
                patch.object(tf.time, 'sleep'), patch.object(tf, 'member', side_effect=[False, True]), \
                patch.object(tf, 'internal_state', side_effect=['READY_FOR_BETA_TESTING', 'IN_BETA_TESTING']):
            tf.deliver('app', 'internal', '0.0.1', '27', None, attempts=2)
            asc.assert_called_once_with('builds', 'add-groups', '--build-id', 'exact', '--group', 'internal')
        with patch.object(tf, 'asc') as asc, patch.object(tf, 'find_build', return_value=valid), \
                patch.object(tf, 'internal_state', return_value='MISSING_EXPORT_COMPLIANCE'), \
                self.assertRaisesRegex(ValueError, 'MISSING_EXPORT_COMPLIANCE'):
            tf.deliver('app', 'internal', '0.0.1', '27', None, attempts=1)
        asc.assert_not_called()
        with patch.object(tf, 'find_build', return_value=None), self.assertRaisesRegex(ValueError, 'unknown'):
            tf.deliver('app', 'internal', '0.0.1', '27', None, attempts=1)

    def test_apple_failure(self):
        with patch.object(tf, 'find_build', return_value=dict(attributes={'processingState': 'INVALID'})), \
                self.assertRaisesRegex(ValueError, 'rejected'):
            tf.deliver('app', 'group', '0.0.1', '27', None, observe=True)
        with patch.object(tf, 'asc', side_effect=RuntimeError('unknown')) as asc, \
                patch.object(tf, 'next_build', return_value='27'), patch.object(tf, 'find_build', return_value=None), \
                self.assertRaisesRegex(ValueError, 'outcome unknown'):
            tf.deliver('app', 'group', '0.0.1', '27', 'test.ipa', attempts=1)
        asc.assert_called_once()


if __name__ == '__main__':
    unittest.main()
