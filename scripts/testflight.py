#!/usr/bin/env python3
"""Deliver one verified Vibeface build to a single internal TestFlight group."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

from ios_signing import APP_BUNDLE_ID
from release_format import require


def asc(*args):
    # Never stream tool output: upload errors may contain signed storage URLs.
    write = args[:2] in (('builds', 'upload'), ('builds', 'add-groups'))
    for attempt in range(1 if write else 3):
        if attempt:
            time.sleep(3)
        try:
            result = subprocess.run(['asc', *args, '--output', 'json'], capture_output=True,
                                    timeout=1200 if write else 90, check=True)
            return json.loads(result.stdout)
        except (OSError, subprocess.SubprocessError, ValueError):
            continue
    raise RuntimeError('App Store Connect request failed: ' + ' '.join(args[:2]))


def rows(*args):
    items = asc(*args, '--paginate')['data']
    require(items is None or isinstance(items, list), 'Invalid App Store Connect collection')
    return items or []


def destination():
    apps = rows('apps', 'list', '--bundle-id', APP_BUNDLE_ID)
    require(len(apps) == 1 and apps[0]['attributes']['bundleId'] == APP_BUNDLE_ID, 'Expected the Vibeface app')
    app = apps[0]['id']
    selected = os.getenv('TESTFLIGHT_INTERNAL_GROUP_ID')
    groups = [g for g in rows('testflight', 'groups', 'list', '--app', app, '--internal')
              if g['attributes'].get('isInternalGroup') is True and (not selected or selected == g['id'])]
    require(len(groups) == 1, 'Configure a unique internal TestFlight group for Vibeface')
    return app, groups[0]['id']


def next_build(app, version):
    number = str(asc('builds', 'next-build-number', '--app', app, '--version', version,
                     '--platform', 'IOS')['nextBuildNumber'])
    require(re.fullmatch(r'[1-9][0-9]{0,3}', number), 'Invalid or exhausted internal iOS build number')
    return number


def find_build(app, version, number):
    builds = rows('builds', 'list', '--app', app, '--platform', 'IOS', '--version', version,
                  '--build-number', number, '--processing-state', 'all')
    require(len(builds) <= 1, 'Ambiguous TestFlight build')
    if not builds:
        return None
    build = builds[0]
    require(build['attributes']['version'] == number and not build['attributes'].get('expired'),
            'Mismatched or expired TestFlight build')
    return build


def member(group, build):
    return any(x['id'] == build and x['type'] == 'builds' for x in
               rows('testflight', 'groups', 'links', 'view', '--group-id', group, '--type', 'builds'))


def internal_state(build):
    return asc('builds', 'build-beta-detail', 'view', '--build-id', build)['data']['attributes']['internalBuildState']


def deliver(app, group, version, number, ipa, *, observe=False, attempts=90):
    if ipa is not None:
        require(not observe, 'Observation cannot upload an IPA')
        require(find_build(app, version, number) is None and next_build(app, version) == number,
                'Build number already used, reserved or stale. Reconcile before another upload.')
        try:
            asc('builds', 'upload', '--app', app, '--ipa', str(ipa), '--version', version,
                '--build-number', number, '--platform', 'IOS', '--checksum')
        except RuntimeError:
            # A concurrent uploader may own that number. Never assign an unconfirmed upload.
            raise ValueError('Upload outcome unknown. Use observe on this build. Do not repeat the upload.') from None
    elif not observe:
        require(find_build(app, version, number) is not None, 'Cannot assign an unknown Apple build')
    assigned = observe
    for attempt in range(attempts):
        if attempt:
            time.sleep(20)
        try:
            item = find_build(app, version, number)
            if item is None:
                continue
            state = item['attributes']['processingState']
            require(state in ('VALID', 'PROCESSING'), 'Apple rejected the uploaded build: ' + state)
            if state != 'VALID':
                continue
            build = item['id']
            beta = internal_state(build)
            require(beta not in ('MISSING_EXPORT_COMPLIANCE', 'EXPIRED', 'PROCESSING_EXCEPTION'),
                    'Apple requires attention: ' + beta)
            if member(group, build):
                if beta == 'IN_BETA_TESTING':
                    print(f'TestFlight iOS {version} ({number}): VALID, internal group verified, {beta}')
                    return
            elif not assigned:
                assigned = True
                asc('builds', 'add-groups', '--build-id', build, '--group', group)
        except RuntimeError:
            print('Reconciling TestFlight state. No write will be replayed.', flush=True)
    raise ValueError('TestFlight delivery unconfirmed. Inspect the exact build and internal group before retrying.')


def verify_receipt(ipa, receipt, version, number, source):
    require(receipt['source_sha'] == source and receipt['bundle_identifier'] == APP_BUNDLE_ID
            and receipt['bundle_short_version'] == version and receipt['build_number'] == number
            and receipt['share_extension']['build_number'] == number
            and receipt['share_extension']['bundle_identifier'] == APP_BUNDLE_ID + '.share'
            and receipt['signed'] is True and receipt['testflight_eligible'] is True
            and receipt['distribution_method'] == 'app-store-connect' and receipt['artifact'] == ipa.name
            and receipt['sha256'] == hashlib.sha256(ipa.read_bytes()).hexdigest(),
            'IPA does not match its verified TestFlight receipt')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('plan', 'deliver', 'observe', 'assign'))
    parser.add_argument('--version', required=True)
    parser.add_argument('--build')
    parser.add_argument('--ipa', type=Path)
    parser.add_argument('--receipt', type=Path)
    args = parser.parse_args()
    require(re.fullmatch(r'\d+\.\d+\.\d+', args.version), 'Invalid iOS marketing version')
    app, group = destination()
    if args.action == 'plan':
        print(next_build(app, args.version))
        return
    require(args.build and re.fullmatch(r'[1-9][0-9]{0,3}', args.build), 'Expected an exact build number')
    if args.action == 'deliver':
        require(args.ipa and args.ipa.is_file() and args.receipt, 'Expected a verified IPA and receipt')
        verify_receipt(args.ipa, json.loads(args.receipt.read_text()), args.version, args.build,
                       subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip())
    else:
        require(args.ipa is None and args.receipt is None, 'Existing builds never accept an upload')
    deliver(app, group, args.version, args.build, args.ipa, observe=args.action == 'observe')


if __name__ == '__main__':
    try:
        main()
    except (ValueError, RuntimeError, KeyError, TypeError) as error:
        sys.exit(str(error))
