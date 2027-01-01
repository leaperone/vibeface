#!/usr/bin/env python3
"""Freeze one internal build from a green main commit, without creating release tags."""
import argparse
import datetime
import json
import os
from pathlib import Path
import re

import release_context
import release_github
import release_publisher
import release_source
from release_format import GITHUB_REPO, require


def trusted_source(env, head):
    require(env.get('GITHUB_REPOSITORY') == GITHUB_REPO and env.get('GITHUB_REF') == 'refs/heads/main'
            and env.get('GITHUB_EVENT_NAME') == 'workflow_dispatch' and env.get('GITHUB_SHA') == head
            and env.get('GITHUB_WORKFLOW_REF') == f'{GITHUB_REPO}/.github/workflows/release-mobile-test.yml@refs/heads/main',
            'Internal builds require a manual dispatch from the official main branch')
    require(env.get('GITHUB_RUN_ATTEMPT') == '1', 'Reconcile the original run before a new dispatch')


def set_number(path, platform, number):
    data = json.loads(path.read_text())
    if platform == 'ios':
        require(re.fullmatch(r'[1-9][0-9]{0,3}', number), 'Invalid iOS test build number')
        data['expo']['ios']['buildNumber'] = number
    else:
        require(re.fullmatch(r'[1-9][0-9]{7,9}', number) and 30_000_000 <= int(number) <= 2_147_483_647,
                'Invalid Android test version code')
        data['expo']['android']['versionCode'] = int(number)
    path.write_text(json.dumps(data, indent=2, ensure_ascii=False) + '\n')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('plan', 'ios', 'android'))
    args = parser.parse_args()
    source = release_context.identity('mobile')
    head = source['source_commit']
    trusted_source(os.environ, head)
    path = release_context.ROOT / 'apps/mobile/app.json'
    if args.action != 'plan':
        number = os.environ['IOS_BUILD' if args.action == 'ios' else 'INTERNAL_VERSION_CODE']
        set_number(path, args.action, number)
        return
    release_publisher.require_ci({'ci_source_commit': head})
    run = release_github.github_json('actions/runs/' + os.environ['GITHUB_RUN_ID'])
    require(run['head_sha'] == head, 'Workflow and checkout differ')
    created = datetime.datetime.fromisoformat(run['created_at'].replace('Z', '+00:00'))
    code, _ = release_source.build_numbers(created.astimezone(datetime.timezone.utc).strftime('%Y%m%d%H%M%S'))
    marketing = json.loads(path.read_text())['expo']['version']
    require(re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', marketing), 'Invalid marketing version')
    with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
        print('version=' + source['version'], 'marketing=' + marketing, 'code=' + str(code), sep='\n', file=output)


if __name__ == '__main__':
    main()
