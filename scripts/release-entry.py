#!/usr/bin/env python3
"""Validate a fixed application's release source and publication intent."""

import sys
sys.dont_write_bytecode = True
import release_context
import release_format
import release_publisher
import argparse
import os


def resolve_entry(app, environ=None):
    env = os.environ if environ is None else environ
    release_format.require(app in release_format.APPS, 'unknown release application')
    tag, intent = env['RELEASE_TAG'], env['PUBLISH']
    release_format.require(intent in ('true', 'false'), 'PUBLISH must be true or false')
    publish = intent == 'true'
    if publish:
        release_format.require(env['GITHUB_REPOSITORY'] == release_format.GITHUB_REPO, 'publication requires the official repository')
        release_format.require(tag and env['GITHUB_REF'] == 'refs/tags/' + tag, 'publication requires exact tag ref')
    result = release_publisher.plan(app, tag or None, require_main=publish, publishing=publish)
    release_format.require(result['source_commit'] == env['GITHUB_SHA'], 'build source differs from workflow commit')
    if result['channel'] == 'stable':
        if app in ('core', 'cli', 'desktop'):
            release_format.require(env.get('WINDOWS_SIGNING_CONFIGURED') == 'true', 'stable native release requires Windows signing')
        if app == 'mobile':
            release_format.require(env.get('ANDROID_SIGNING_CONFIGURED') == 'true', 'stable Mobile release requires Android release signing')
            release_format.require(env.get('IOS_SIGNING_CONFIGURED') == 'true', 'stable Mobile release requires iOS distribution signing')
    result['publish'] = publish
    if app == 'mobile':
        result['android_signed'] = env.get('ANDROID_SIGNING_CONFIGURED') == 'true'
    return result


def write_outputs(result, output_path):
    with open(output_path, 'a') as output:
        for key in ('app', 'version', 'tag', 'source_commit', 'channel'):
            value = result[key]
            release_format.require(isinstance(value, str) and '\n' not in value and '\r' not in value, 'identity output must be one line')
            output.write(f'{key}={value}\n')
        output.write('publish=' + str(result['publish']).lower() + '\n')
        if result['app'] == 'mobile':
            output.write('android_signed=' + str(result['android_signed']).lower() + '\n')
        if result['app'] == 'desktop':
            pins = release_context.dependencies('desktop', required=True)
            output.write('runtime_tag=' + pins['cli']['tag'] + '\n')


def self_test():
    import tempfile
    from unittest.mock import patch
    source = 'a' * 40
    for app in release_format.APPS:
        context = dict(app=app, version='0.0.1-hourly.20261114090000', channel='hourly', tag=app+'-v0.0.1-hourly.20261114090000', source_commit=source)
        env = dict(RELEASE_TAG=context['tag'], PUBLISH='true', GITHUB_REPOSITORY=release_format.GITHUB_REPO,
                   GITHUB_REF='refs/tags/'+context['tag'], GITHUB_SHA=source)
        with patch.object(release_publisher, 'plan', side_effect=lambda *_, c=context, **__: c.copy()):
            if app == 'mobile':
                build_only = resolve_entry(app, env | {'PUBLISH': 'false'})
                assert build_only['publish'] is False and build_only['android_signed'] is False
                unsigned = resolve_entry(app, env)
                assert unsigned['publish'] is True and unsigned['android_signed'] is False
                env['ANDROID_SIGNING_CONFIGURED'] = 'true'
                signed = resolve_entry(app, env)
                assert signed['publish'] is True and signed['android_signed'] is True
                with tempfile.TemporaryDirectory() as folder:
                    for result, expected_line in ((unsigned, 'android_signed=false'), (signed, 'android_signed=true')):
                        path = os.path.join(folder, expected_line)
                        write_outputs(result, path)
                        with open(path) as output:
                            assert expected_line in output.read().splitlines()
            else:
                resolved = resolve_entry(app, env)
                assert resolved['publish'] is True and 'android_signed' not in resolved
                if app != 'desktop':
                    with tempfile.TemporaryDirectory() as folder:
                        path = os.path.join(folder, 'out')
                        write_outputs(resolved, path)
                        with open(path) as output:
                            assert 'android_signed=' not in output.read()
            assert resolve_entry(app, env)['publish'] is True
            for change in ({'GITHUB_REPOSITORY':'fork/repo'}, {'GITHUB_REF':'refs/heads/main'}, {'PUBLISH':'yes'}, {'GITHUB_SHA':'b'*40}):
                try:
                    resolve_entry(app, env | change)
                except ValueError:
                    pass
                else:
                    raise AssertionError('untrusted publication context accepted')
        if app == 'mobile':
            stable = dict(app='mobile', version='1.0.0', channel='stable', tag='mobile-v1.0.0', source_commit=source)
            stable_env = dict(RELEASE_TAG=stable['tag'], PUBLISH='true', GITHUB_REPOSITORY=release_format.GITHUB_REPO,
                              GITHUB_REF='refs/tags/'+stable['tag'], GITHUB_SHA=source, IOS_SIGNING_CONFIGURED='true')
            with patch.object(release_publisher, 'plan', side_effect=lambda *_, c=stable, **__: c.copy()):
                try:
                    resolve_entry(app, stable_env)
                except ValueError as error:
                    assert 'Android release signing' in str(error)
                else:
                    raise AssertionError('unsigned stable Android release accepted')
                stable_signed = resolve_entry(app, stable_env | {'ANDROID_SIGNING_CONFIGURED': 'true'})
                assert stable_signed['publish'] is True and stable_signed['android_signed'] is True
    print('Independent release entry self-test passed')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--app', choices=release_format.APPS)
    parser.add_argument('--self-test', action='store_true')
    args = parser.parse_args()
    if args.self_test:
        self_test()
    else:
        write_outputs(resolve_entry(args.app), os.environ['GITHUB_OUTPUT'])


if __name__ == '__main__':
    main()
