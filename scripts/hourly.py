#!/usr/bin/env python3
"""Reconcile hourly Core and daily client releases from verified main sources."""

import sys
sys.dont_write_bytecode = True
import release_context
import release_format
import release_publisher
import release_source
import argparse
import datetime
import fnmatch
import hashlib
import json
import os
import re
import subprocess
import time
from zoneinfo import ZoneInfo


COORDINATOR_SCHEMA = 4
REPO = release_format.GITHUB_REPO
CLIENT_APPS = ('app', 'cli', 'desktop', 'mobile')
CLIENT_TIME_ZONE = 'America/Los_Angeles'
CLIENT_RELEASE_HOUR = 18
PENDING = {'dispatched', 'dispatched_existing_tag', 'in_progress', 'waiting_for_manifest'}
INPUTS = {
    'core': ('apps/core/*', 'crates/protocol/*', 'crates/control/*', 'crates/bridge/*', 'crates/secure/*', 'crates/client/*', 'crates/delivery/*', 'Cargo.toml', 'Cargo.lock', '.cargo/*', 'config/*', 'rust-toolchain*', 'scripts/sign-release.sh', 'scripts/windows-signing.mjs', 'scripts/private-control.mjs', 'scripts/release-rustflags.py', '.github/workflows/release-native.yml'),
    'app': ('apps/app/*', 'packages/client/*', 'packages/theme/*', 'crates/secure/*', 'Cargo.toml', 'Cargo.lock', 'rust-toolchain*', 'pnpm*', 'package.json', 'scripts/build-web*', 'scripts/check-web.sh', 'scripts/build-inputs.py'),
    'cli': ('apps/cli/*', 'crates/control/*', 'crates/client/*', 'crates/bridge/*', 'crates/native-transport/*', 'crates/secure/*', 'crates/protocol/*', 'Cargo.toml', 'Cargo.lock', '.cargo/*', 'rust-toolchain*', 'install.sh', 'scripts/install*', 'scripts/package-*', 'scripts/offline-docs*', 'packages/docs/*', 'scripts/release-contract.mjs', 'scripts/release-metadata.mjs', 'scripts/fixtures/release-contract.json', 'scripts/windows-signing.mjs', 'scripts/private-control.mjs'),
    'desktop': ('apps/desktop/*', 'crates/client/*', 'crates/native-transport/*', 'crates/secure/*', 'crates/bridge/*', 'crates/control/*', 'crates/protocol/*', 'Cargo.toml', 'Cargo.lock', '.cargo/*', 'scripts/build-desktop.mjs', 'scripts/verify-desktop.mjs', 'scripts/release-contract.mjs', 'scripts/release-metadata.mjs', 'scripts/fixtures/release-contract.json', 'scripts/sealed-runtime.mjs', 'scripts/private-control.mjs', 'scripts/zip-directory.py', 'scripts/windows-signing.mjs', 'scripts/import-mac-identity.sh', '.github/actions/native-desktop/*'),
    'mobile': ('apps/mobile/*', 'packages/client/*', 'packages/theme/*', 'packages/secure-native/*', 'crates/secure/*', 'crates/secure-ffi/*', 'crates/native-transport/*', 'crates/protocol/*', 'Cargo.toml', 'Cargo.lock', 'rust-toolchain*', 'pnpm*', 'package.json', 'scripts/build-mobile*', 'scripts/build-ios*', 'scripts/verify-ios*', 'scripts/ios_device.py', 'scripts/ios_signing.py', 'scripts/android_signing.py', '.github/workflows/release-apps.yml', '.github/workflows/release-ios.yml', '.github/actions/ios-compilation-cache-key/action.yml'),
    'www': ('apps/www/*', 'packages/docs/*', 'packages/theme/*', 'pnpm*', 'package.json'),
}
COMMON = ('scripts/release_component_identity.py', 'scripts/release_format.py', 'scripts/release_context.py', 'scripts/release_source.py', 'scripts/release_archive.py', 'scripts/release_inventory.py', 'scripts/release_github.py', 'scripts/release_publisher.py', 'scripts/release_assembly.py', 'scripts/release.py', 'scripts/release-entry.py', '.github/workflows/release-collect.yml', '.github/workflows/release-publish.yml', '.github/actions/setup-js/action.yml')

def input_digest(app, source, root=None):
    patterns = (*INPUTS[app], *COMMON, '.github/workflows/' + release_format.WORKFLOWS[app])
    if app != 'www':
        patterns += ('.github/actions/setup-rust/action.yml',)
    if app == 'app':
        patterns += ('.github/actions/setup-web-crypto/action.yml', 'scripts/wasm-bindgen-version.py')
    if app in ('core', 'app', 'www'):
        patterns += ('scripts/release-dispatch.py', '.github/workflows/release-deploy.yml')
    if app in ('cli', 'desktop'):
        patterns += ('.github/actions/setup-release-gh/action.yml',)
    if app == 'cli':
        patterns += ('.github/workflows/release-native.yml', '.github/workflows/release-compose.yml', '.github/workflows/npm-publish.yml', 'scripts/publish-npm.mjs')
    if app == 'desktop':
        patterns += ('.github/workflows/release-desktop.yml',)
    entries = release_context.git('ls-tree', '-r', source, root=root).splitlines()
    selected = []
    for line in entries:
        header, path = line.split('\t', 1)
        if any(fnmatch.fnmatchcase(path, pattern) for pattern in patterns):
            selected.append(header + '\t' + path)
    release_format.require(selected, 'application has no tracked build inputs')
    return hashlib.sha256('\n'.join(selected).encode()).hexdigest()


def api(path, method='GET', data=None, missing=False, *, release_app=False):
    args = ['gh', 'api', '--method', method, f'repos/{REPO}/{path}']
    if data is not None:
        args += ['--input', '-']
    env = os.environ.copy()
    if release_app:
        env['GH_TOKEN'] = env['RELEASE_TAG_TOKEN']
    env.pop('RELEASE_TAG_TOKEN', None)
    result = subprocess.run(args, input=json.dumps(data) if data is not None else None, capture_output=True, text=True, env=env)
    if missing and result.returncode and '(HTTP 404)' in result.stderr:
        return None
    release_format.require(result.returncode == 0, f'GitHub {method} request failed: {path}')
    return json.loads(result.stdout) if result.stdout.strip() else None


def supports_release_gates(source):
    # Tag pushes execute the workflows in that source, including during catch-up.
    marker = f'COORDINATOR_SCHEMA = {COORDINATOR_SCHEMA}'.encode()
    return marker in release_context.blob(source, 'scripts/hourly.py').splitlines()


def green_main(cutoff=None):
    query = 'actions/workflows/ci.yml/runs?branch=main&event=push&status=success&per_page=100'
    if cutoff is not None:
        query += '&created=%3C%3D' + cutoff.strftime('%Y-%m-%dT%H:%M:%SZ')
    runs = api(query)['workflow_runs']
    green = {r['head_sha'] for r in runs if r['head_branch'] == 'main' and r['path'] == '.github/workflows/ci.yml'
             and r['repository']['full_name'] == REPO and r['head_repository']['full_name'] == REPO
             and (cutoff is None or datetime.datetime.fromisoformat(r['updated_at']) <= cutoff)}
    required = {'.github/workflows/' + path for path in release_format.WORKFLOWS.values()}
    for source in release_context.git('rev-list', '--first-parent', '-n', '200', 'origin/main').splitlines():
        if source not in green:
            continue
        paths = set(release_context.git('ls-tree', '-r', '--name-only', source, '--', '.github/workflows').splitlines())
        if required <= paths:
            if supports_release_gates(source):
                return source
            if cutoff is not None:
                return None
    raise ValueError('no successful main push CI source contains the independent release workflows')


def tag_commit(tag):
    ref = api('git/ref/tags/' + tag, missing=True)
    if ref is None:
        return None
    item = ref['object']
    for _ in range(8):
        if item['type'] == 'commit':
            return item['sha']
        release_format.require(item['type'] == 'tag', 'release tag is not a commit')
        item = api('git/tags/' + item['sha'])['object']
    raise ValueError('tag nesting is too deep')


def release_runs(app, tag, source):
    runs = api(f'actions/workflows/{release_format.WORKFLOWS[app]}/runs?branch={tag}&head_sha={source}&per_page=100')['workflow_runs']
    return [r for r in runs if r['head_sha'] == source and r['head_branch'] == tag and r['repository']['full_name'] == REPO
            and r.get('display_title', '').endswith('/ publish')]


def ensure_release_run(app, tag, source):
    runs = release_runs(app, tag, source)
    if not runs:
        runs = reconcile(lambda: api(f'actions/workflows/{release_format.WORKFLOWS[app]}/dispatches', 'POST',
                                    {'ref': tag, 'inputs': {'tag': tag, 'publish': 'true'}}),
                         lambda: release_runs(app, tag, source), 'release dispatch')
    return runs


def release_run_after_tag(app, tag, source):
    for attempt in range(19):
        runs = release_runs(app, tag, source)
        if runs:
            return runs
        if attempt < 18:
            time.sleep(5)
    return []


def reconcile(write, read, description):
    try:
        write()
    except (ValueError, subprocess.SubprocessError):
        pass
    for _ in range(18):
        result = read()
        if result:
            return result
        time.sleep(5)
    raise ValueError(description + ' result is unknown; reconcile before retrying')


def version_key(value):
    channel = release_format.version(value)
    base, _, pre = value.partition('-')
    return (*map(int, base.split('.')), {'hourly': 0, 'rc': 1, 'stable': 2}[channel], int(pre.split('.')[-1]) if pre else 0)


def is_ancestor(ancestor, source):
    return subprocess.run(['git', 'merge-base', '--is-ancestor', ancestor, source], cwd=release_context.ROOT).returncode == 0


def pending_attempt(app, base, batch, pins):
    """Reuse pending builds and cap retries for the same release inputs."""
    tags = []
    for tag in release_context.git('tag', '--list', app + '-v*-hourly.*').splitlines():
        try:
            tags.append((version_key(release_format.parse_tag(tag)[1]), tag))
        except ValueError:
            continue
    tags = [tag for _, tag in sorted(tags, reverse=True)]
    failures = 0
    for tag in tags:
        source = release_context.git('rev-parse', tag + '^{commit}')
        try:
            parent, attempt_batch = release_source.verify(source, app)
        except ValueError:
            continue
        if attempt_batch > batch or not is_ancestor(parent, base):
            continue
        if input_digest(app, parent) != input_digest(app, base):
            break
        previous_pins = json.loads(release_context.blob(source, f'releases/{app}.json')) if release_format.DEPENDENCIES[app] else {}
        if previous_pins != pins:
            break
        runs = release_runs(app, tag, source)
        if not runs:
            if not supports_release_gates(parent):
                break
            ensure_release_run(app, tag, source)
            return {'status': 'dispatched_existing_tag', 'tag': tag}
        if any(run['status'] != 'completed' for run in runs):
            return {'status': 'in_progress', 'tag': tag}
        if any(run['conclusion'] == 'success' for run in runs):
            return {'status': 'waiting_for_manifest', 'tag': tag}
        failures += 1
        if failures >= 2:
            return {'status': 'failed_source_requires_fix', 'tag': tag}
    return None


def require_coordinator_context():
    release_format.require(os.environ.get('GH_TOKEN') and os.environ.get('GITHUB_REPOSITORY') == REPO
                    and os.environ.get('GITHUB_REF') == 'refs/heads/main', 'coordinator runs only from main in Actions')
    release_format.require(os.environ.get('RELEASE_TAG_TOKEN'), 'coordinator requires the release App tag token')


def complete_manifest(record):
    if record and not record['draft']:
        return next((asset for asset in record['assets'] if asset['name'] == 'release.json'), None)
    return None


def latest_release_tags(apps, core_cutoff=None):
    pages = json.loads(gitless_gh('api', '--paginate', '--slurp', f'repos/{REPO}/releases?per_page=100'))
    newest = {}
    for record in (item for page in pages for item in page):
        try:
            app, value, channel = release_format.parse_tag(record['tag_name'])
        except ValueError:
            continue
        if app not in apps or channel != 'hourly':
            continue
        manifest = complete_manifest(record)
        if not manifest or (app == 'core' and core_cutoff is not None
                            and datetime.datetime.fromisoformat(manifest['created_at']) > core_cutoff):
            continue
        candidate = (version_key(value), record['tag_name'])
        if app not in newest or candidate > newest[app]:
            newest[app] = candidate
    return {app: tag for app, (_, tag) in newest.items()}


def published_pin(tag):
    info, _, sha = release_publisher.published(tag)
    return {key: info[key] for key in ('tag', 'version', 'source_commit')} | {'manifest_sha256': sha}


def signed_source(app, base, batch, pins):
    # GitHub signs the Actions bot commit only when author and committer are omitted;
    # GitHub-signed API commits keep author = github-actions[bot] and record committer = GitHub <noreply@github.com>.
    _, changes = release_source.generated(app, base, batch, pins)
    tree = release_source.expected_tree(app, base, batch, pins)
    remote = api('git/trees', 'POST', {
        'base_tree': release_context.git('rev-parse', base + '^{tree}'),
        'tree': [{'path': path, 'mode': '100644', 'type': 'blob', 'content': data.decode('utf-8')}
                 for path, data in changes.items()]})
    release_format.require(remote['sha'] == tree, 'generated remote tree differs from the local release tree')
    message = f'chore(release): {app} hourly {batch}'
    commit = api('git/commits', 'POST', {'tree': tree, 'message': message, 'parents': [base]})
    source = commit['sha']
    release_format.require(re.fullmatch(release_format.COMMIT, source), 'invalid generated commit')
    proof = api('git/commits/' + source)
    proof = proof if isinstance(proof, dict) else {}
    verification = proof.get('verification') if isinstance(proof.get('verification'), dict) else {}
    verified = verification.get('verified')
    reason = verification.get('reason')
    author = proof.get('author') if isinstance(proof.get('author'), dict) else {}
    committer = proof.get('committer') if isinstance(proof.get('committer'), dict) else {}
    author_email = author.get('email')
    committer_email = committer.get('email')
    committer_name = committer.get('name')
    proof_tree = proof.get('tree').get('sha') if isinstance(proof.get('tree'), dict) else None
    raw_parents = proof.get('parents')
    proof_parents = (
        [parent.get('sha') for parent in raw_parents]
        if isinstance(raw_parents, list) and all(isinstance(parent, dict) for parent in raw_parents)
        else None
    )
    mismatches = []
    if not (verified is True and reason == 'valid'):
        mismatches.append('verification')
    if proof.get('sha') != source:
        mismatches.append('sha')
    if proof_tree != tree:
        mismatches.append('tree')
    if proof.get('message') != message:
        mismatches.append('message')
    if proof_parents != [base]:
        mismatches.append('parents')
    mismatches.extend(release_source.identity_mismatches(author_email, committer_email, committer_name))
    release_format.require(
        not mismatches,
        'refusing to tag an unverified or unexpected release commit '
        f"(mismatches={','.join(mismatches)}, verified={verified!r}, reason={reason!r}, "
        f'author_email={author_email!r}, committer_email={committer_email!r}, '
        f'committer_name={committer_name!r})',
    )
    return source


def reconcile_app(app, base, batch, pins, previous_tag):
    release_format.require(app == 'core' or app in CLIENT_APPS, 'application has no scheduled release')
    value = release_source.hourly_version(app, base, batch)
    tag = release_format.release_tag_for(app, value)
    if previous_tag:
        previous, _, _ = release_publisher.published(previous_tag)
        old_base = release_source.validate_source(previous['source_commit'], app)['ci_source_commit']
        release_format.require(version_key(previous['version']) <= version_key(value) and is_ancestor(old_base, base),
                               'coordinator will not publish an older main source or version')
        if input_digest(app, old_base) == input_digest(app, base) and previous['dependencies'] == pins:
            return {'status': 'unchanged', 'tag': previous_tag}
    source = tag_commit(tag)
    created = False
    if source is None:
        pending = pending_attempt(app, base, batch, pins)
        if pending:
            return pending
        source = signed_source(app, base, batch, pins)
        actual = reconcile(lambda: api('git/refs', 'POST', {'ref': 'refs/tags/' + tag, 'sha': source}, release_app=True),
                           lambda: tag_commit(tag), 'tag creation')
        release_format.require(actual == source, 'tag points to another source')
        release_context.git('fetch', '--quiet', 'origin', 'refs/tags/' + tag + ':refs/tags/' + tag)
        release_format.require(release_source.verify(source, app) == (base, batch), 'generated source failed verification')
        created = True
    else:
        try:
            identity = release_source.verify(source, app)
        except ValueError:
            return {'status': 'hour_occupied', 'tag': tag}
        if identity != (base, batch) or (pins and json.loads(release_context.blob(source, f'releases/{app}.json')) != pins):
            return {'status': 'hour_occupied', 'tag': tag}
    runs = release_run_after_tag(app, tag, source) if created else ensure_release_run(app, tag, source)
    if created and not runs:
        runs = ensure_release_run(app, tag, source)
    return {'status': 'dispatched', 'tag': tag, 'runs': [r['html_url'] for r in runs]}


def report_core_lag(now, base, outcome):
    if not os.environ.get('GITHUB_STEP_SUMMARY'):
        return
    try:
        previous = api('actions/workflows/hourly.yml/runs?branch=main&status=success&per_page=1')['workflow_runs']
        previous_time = previous[0]['updated_at'] if previous else None
        age = int((now - datetime.datetime.fromisoformat(previous_time)).total_seconds()) if previous_time else None
        summary = {'previous_success': previous_time, 'gap_seconds': age,
                   'main_commit': base, 'status': outcome['status'], 'tag': outcome.get('tag')}
        with open(os.environ['GITHUB_STEP_SUMMARY'], 'a') as output:
            print('Core reconciliation', json.dumps(summary), file=output)
        if age is None or age > 7200:
            print('::warning::No successful Core reconciliation in the previous two hours')
    except (OSError, ValueError, KeyError, subprocess.SubprocessError):
        print('::warning::Core reconciliation history unavailable')


def run_hourly(now):
    require_coordinator_context()
    batch = now.astimezone(datetime.timezone.utc).strftime('%Y%m%d%H%M%S')
    release_context.git('fetch', '--quiet', 'origin', 'main', '--tags')
    base = green_main()
    previous = latest_release_tags(('core',))
    previous_tag = previous.get('core')
    if previous_tag and version_key(release_format.parse_tag(previous_tag)[1]) > version_key(release_source.hourly_version('core', base, batch)):
        outcomes = {'core': {'status': 'superseded', 'tag': previous_tag}}
    else:
        outcomes = {'core': reconcile_app('core', base, batch, {}, previous_tag)}
    print(json.dumps({'batch': batch, 'main_commit': base, 'applications': outcomes}, indent=2))
    report_core_lag(now, base, outcomes['core'])
    release_format.require(outcomes['core']['status'] != 'failed_source_requires_fix', 'Core release retries exhausted')
    return outcomes


def client_cutoff(created_at):
    local = created_at.astimezone(ZoneInfo(CLIENT_TIME_ZONE))
    slot = local.replace(hour=CLIENT_RELEASE_HOUR, minute=0, second=0, microsecond=0)
    if local < slot:
        slot -= datetime.timedelta(days=1)
    return slot.astimezone(datetime.timezone.utc)


def client_batch_cutoff(created_at, event):
    if event in ('schedule', 'workflow_run'):
        return client_cutoff(created_at)
    release_format.require(event == 'workflow_dispatch', 'clients require the daily schedule or manual dispatch')
    return created_at.astimezone(datetime.timezone.utc)


def client_source(cutoff, batch):
    # A forced CI rerun can change which runs the API reports as green at the cutoff.
    # Each generated tag records the main parent selected when the batch began.
    sources = set()
    for app in CLIENT_APPS:
        for tag in release_context.git('tag', '--list', f'{app}-v*-hourly.*').splitlines():
            try:
                _, version, _ = release_format.parse_tag(tag)
            except ValueError:
                continue
            tag_batch = version.rsplit('.', 1)[1]
            if tag_batch < batch:
                continue
            source = release_context.git('rev-parse', tag + '^{commit}')
            try:
                parent, generated_batch = release_source.verify(source, app)
            except ValueError:
                continue
            if generated_batch != tag_batch or not is_ancestor(parent, 'origin/main'):
                continue
            if tag_batch > batch:
                return None
            sources.add(parent)
    release_format.require(len(sources) <= 1, 'daily client tags disagree on the selected main source')
    if not sources:
        return green_main(cutoff)
    base = sources.pop()
    return base if supports_release_gates(base) else None


def client_core_pin(batch, base, previous):
    for tag in release_context.git('tag', '--list', f'cli-v*-hourly.{batch}').splitlines():
        try:
            _, version, _ = release_format.parse_tag(tag)
        except ValueError:
            continue
        if version.rsplit('.', 1)[1] != batch:
            continue
        source = release_context.git('rev-parse', tag + '^{commit}')
        try:
            parent, generated_batch = release_source.verify(source, 'cli')
        except ValueError:
            continue
        if generated_batch != batch or parent != base:
            continue
        recorded = json.loads(release_context.blob(source, 'releases/cli.json')).get('core')
        release_format.validate_pin('core', recorded)
        pin = published_pin(recorded['tag'])
        release_format.require(pin == recorded, 'recorded Core dependency pin differs from published release')
        return pin
    release_format.require('core' in previous, 'no complete Core release at the daily cutoff')
    return published_pin(previous['core'])


def run_clients():
    require_coordinator_context()
    event = os.environ.get('GITHUB_EVENT_NAME')
    release_format.require(event in ('schedule', 'workflow_dispatch', 'workflow_run'), 'unexpected client coordinator trigger')
    run = api('actions/runs/' + os.environ['GITHUB_RUN_ID'])
    created = datetime.datetime.fromisoformat(run['created_at'])
    cutoff = client_batch_cutoff(created, event)
    print(json.dumps({'trigger': event, 'cutoff': cutoff.isoformat(), 'lag_seconds': int((created - cutoff).total_seconds())}))
    batch = cutoff.strftime('%Y%m%d%H%M%S')
    recent = api(f"actions/workflows/{run['workflow_id']}/runs?branch=main&per_page=100")['workflow_runs']
    for candidate in recent:
        candidate_event = candidate.get('event')
        if candidate_event not in ('schedule', 'workflow_dispatch', 'workflow_run') or candidate.get('conclusion') in ('cancelled', 'skipped'):
            continue
        latest_cutoff = client_batch_cutoff(datetime.datetime.fromisoformat(candidate['created_at']), candidate_event)
        if latest_cutoff > cutoff:
            print(json.dumps({'batch': batch, 'status': 'superseded', 'newer_cutoff': latest_cutoff.isoformat()}))
            return {}
        if (event != 'workflow_dispatch' and latest_cutoff == cutoff
                and candidate_event != 'workflow_dispatch' and candidate.get('conclusion') == 'success'
                and str(candidate.get('id')) != os.environ['GITHUB_RUN_ID']):
            print(json.dumps({'batch': batch, 'status': 'already_reconciled'}))
            return {}
    release_context.git('fetch', '--quiet', 'origin', 'main', '--tags')
    base = client_source(cutoff, batch)
    if base is None:
        print(json.dumps({'batch': batch, 'status': 'superseded', 'reason': 'newer tag or incompatible release workflows'}))
        return {}
    previous = latest_release_tags(('core', *CLIENT_APPS), core_cutoff=cutoff)
    ready, outcomes, active = {}, {}, {}
    try:
        ready['core'] = client_core_pin(batch, base, previous)
    except (ValueError, subprocess.SubprocessError) as error:
        outcomes['core_dependency'] = {'status': 'failed', 'error': str(error)}

    while True:
        for app, (tag, source) in list(active.items()):
            try:
                runs = release_runs(app, tag, source)
                if app not in ready:
                    manifest = complete_manifest(api('releases/tags/' + tag, missing=True))
                    if manifest:
                        ready[app] = published_pin(tag)
                        if manifest.get('created_at'):
                            published_at = datetime.datetime.fromisoformat(manifest['created_at'])
                            print(json.dumps({'app': app, 'tag': tag,
                                              'manifest_lag_seconds': int((published_at - cutoff).total_seconds())}))
                if any(r['status'] != 'completed' for r in runs):
                    continue
                successful = app in ready and any(r['conclusion'] == 'success' for r in runs)
                status = outcomes[app]['status'] if outcomes[app]['status'] == 'unchanged' else 'released'
                outcomes[app] = {'status': status if successful else 'failed', 'tag': tag,
                                 'runs': [r['html_url'] for r in runs]}
            except (ValueError, subprocess.SubprocessError) as error:
                outcomes[app] = {'status': 'failed', 'tag': tag, 'error': str(error)}
            del active[app]
            print(json.dumps({app: outcomes[app]}), flush=True)

        for app in CLIENT_APPS:
            dependencies = release_format.DEPENDENCIES[app]
            if app in outcomes or any(dependency not in ready for dependency in dependencies):
                continue
            try:
                pins = {dependency: ready[dependency] for dependency in dependencies}
                outcome = reconcile_app(app, base, batch, pins, previous.get(app))
                tag = outcome['tag']
                if outcome['status'] in PENDING:
                    source = tag_commit(tag)
                    release_format.require(source, 'dispatched release tag could not be resolved')
                    active[app] = (tag, source)
                elif outcome['status'] == 'unchanged':
                    ready[app] = published_pin(tag)
                    active[app] = (tag, ready[app]['source_commit'])
                outcomes[app] = outcome
            except (ValueError, subprocess.SubprocessError) as error:
                outcomes[app] = {'status': 'failed', 'error': str(error)}
            print(json.dumps({app: outcomes[app]}), flush=True)
        if not active:
            break
        time.sleep(20 if any(app not in outcomes for app in CLIENT_APPS) else 60)

    for app in CLIENT_APPS:
        if app not in outcomes:
            outcomes[app] = {'status': 'waiting_for_dependencies',
                             'dependencies': [dep for dep in release_format.DEPENDENCIES[app] if dep not in ready]}
    print(json.dumps({'batch': batch, 'main_commit': base, 'applications': outcomes}, indent=2))
    release_format.require(all(outcome['status'] in ('unchanged', 'released') for outcome in outcomes.values()),
                           'daily client release did not complete for every application')
    return outcomes


def gitless_gh(*args):
    return subprocess.check_output(['gh', *args], text=True)


def self_test():
    import unittest.mock as mock
    app = 'cli'
    pin = lambda name: {'tag': name + '-v0.0.1', 'version': '0.0.1', 'source_commit': 'a' * 40, 'manifest_sha256': 'b' * 64}
    pins = {'core': pin('core'), 'app': pin('app')}
    source = release_context.git('rev-parse', 'HEAD')
    for app in release_format.APPS:
        selected = pins if app == 'cli' else {'cli': pin('cli')} if app == 'desktop' else {}
        value, changes = release_source.generated(app, source, '20261114090000', selected)
        assert value == '0.0.1-hourly.20261114090000'
        assert release_source.version_path(app) in changes
        for other in release_format.APPS:
            if other != app:
                assert release_source.version_path(other) not in changes
        if app in release_source.RUST:
            before = release_context.blob(source, 'Cargo.lock').decode().split('[[package]]')
            after = changes['Cargo.lock'].decode().split('[[package]]')
            modified = [a for a, b in zip(before, after) if a != b]
            assert len(modified) == 1 and f'name = "{release_source.RUST[app]}"' in modified[0]
        if app == 'mobile':
            mobile = json.loads(changes[release_source.version_path(app)])['expo']
            expected_code, expected_ios = release_source.build_numbers('20261114090000')
            assert mobile['android']['versionCode'] == expected_code and mobile['ios']['buildNumber'] == expected_ios
    assert input_digest('core', source) == input_digest('core', source)
    with mock.patch.object(release_context, 'git', return_value='100644 blob ' + 'a' * 40 + '\tCargo.toml\n'):
        unchanged = input_digest('app', source)
    for content in ('a', 'b'):
        listing = '100644 blob ' + 'a' * 40 + '\tCargo.toml\n100644 blob ' + content * 40 + '\tscripts/check-web.sh\n'
        with mock.patch.object(release_context, 'git', return_value=listing):
            selected = input_digest('app', source)
        assert selected != unchanged, 'App build input digest must include Web checks'
        unchanged = selected
    for path, consumers in (
        ('.github/actions/setup-js/action.yml', set(release_format.APPS)),
        ('.github/actions/setup-rust/action.yml', set(release_format.APPS) - {'www'}),
        ('.github/actions/setup-web-crypto/action.yml', {'app'}),
        ('scripts/wasm-bindgen-version.py', {'app'}),
    ):
        listing = f'100644 blob base\tpackage.json\n100644 blob base\tCargo.toml\n100644 blob before\t{path}\n'
        with mock.patch.object(release_context, 'git', return_value=listing):
            before = {app: input_digest(app, source) for app in release_format.APPS}
        with mock.patch.object(release_context, 'git', return_value=listing.replace('blob before', 'blob after')):
            changed = {app for app, digest in before.items() if input_digest(app, source) != digest}
        assert changed == consumers, (path, changed)
    assert release_format.DEPENDENCIES == {'core': (), 'app': (), 'cli': ('core', 'app'), 'desktop': ('cli',), 'mobile': (), 'www': ()}
    print('Independent Hourly self-test passed: selected version only, exact pins and per-train build numbers')


def main():
    parser = argparse.ArgumentParser()
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--self-test', action='store_true')
    mode.add_argument('--clients', action='store_true')
    args = parser.parse_args()
    if args.self_test:
        self_test()
    elif args.clients:
        run_clients()
    else:
        run_id = os.environ.get('GITHUB_RUN_ID')
        now = (datetime.datetime.fromisoformat(api('actions/runs/' + run_id)['created_at'])
               if run_id else datetime.datetime.now(datetime.timezone.utc))
        run_hourly(now)


if __name__ == '__main__':
    main()
