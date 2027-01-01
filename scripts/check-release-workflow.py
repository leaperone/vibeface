#!/usr/bin/env python3
"""Validate independent release DAGs and exercise their publication guards."""

import sys
sys.dont_write_bytecode = True
import argparse
import ast
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parent.parent
ENTRIES = {'core': 'release-core.yml', 'app': 'release-app.yml', 'cli': 'release.yml',
           'desktop': 'release-desktop-app.yml', 'mobile': 'release-mobile.yml', 'www': 'release-www.yml'}
TARGETS = {'macos': 'aarch64-apple-darwin', 'linux-x64': 'x86_64-unknown-linux-gnu',
           'linux-arm64': 'aarch64-unknown-linux-gnu', 'windows': 'x86_64-pc-windows-msvc'}
HELPERS = ('release-native.yml', 'release-compose.yml', 'release-desktop.yml', 'release-apps.yml',
           'release-ios.yml', 'release-collect.yml', 'release-publish.yml', 'release-deploy.yml', 'npm-publish.yml')


def require(condition, message):
    if not condition:
        raise ValueError(message)


def jobs(source):
    require('\njobs:\n' in source, 'workflow has no jobs')
    body = source.split('\njobs:\n', 1)[1]
    matches = list(re.finditer(r'^  ([a-z][a-z0-9-]*):\n', body, re.M))
    require(len({match[1] for match in matches}) == len(matches), 'duplicate release job')
    return {match[1]: body[match.end():matches[index + 1].start() if index + 1 < len(matches) else len(body)]
            for index, match in enumerate(matches)}


def events(source):
    match = re.search(r'^on:\n((?: +[^\n]*\n)+)', source, re.M)
    require(match is not None, 'workflow has no event definitions')
    return set(re.findall(r'^  ([a-z_]+):', match[1], re.M))


def needs(block):
    match = re.search(r'^    needs: (.+)$', block, re.M)
    if not match:
        return set()
    value = match[1]
    return set(item.strip() for item in value.strip('[]').split(','))


def scalar(block, name, indent=6):
    match = re.search(r'^' + ' ' * indent + re.escape(name) + r': (.+)$', block, re.M)
    require(match is not None, 'missing release input/output ' + name)
    return match[1].strip("'\"")


def guard(block, indent=4):
    match = re.search(r'^' + ' ' * indent + r'if: (.*)$', block, re.M)
    if not match:
        return ''
    if match[1] not in ('>-', '|'):
        return match[1].strip()
    lines = []
    prefix = ' ' * (indent + 2)
    for line in block[match.end() + 1:].splitlines():
        if line and not line.startswith(prefix):
            break
        lines.append(line.strip())
    return ' '.join(lines)


def evaluate(expression, results=None, publishing=True, cancelled=False, context=None):
    results = results or {}
    expression = expression.removeprefix('${{').removesuffix('}}').strip()
    explicit_status = re.search(r'\b(?:always|cancelled|success|failure)\s*\(', expression)
    success = not cancelled and all(value == 'success' for value in results.values())
    if not expression:
        return success
    expression = expression.replace('always()', 'True').replace('cancelled()', repr(cancelled))
    expression = expression.replace('success()', repr(success)).replace('failure()', repr('failure' in results.values()))
    values = {'needs.identity.outputs.publish': str(publishing).lower(), **(context or {})}
    for name, value in sorted(values.items(), key=lambda pair: -len(pair[0])):
        expression = expression.replace(name, repr(value))
    expression = re.sub(r'needs\.([a-z][a-z0-9-]*)\.result', lambda m: repr(results.get(m[1], 'missing')), expression)
    expression = expression.replace('&&', ' and ').replace('||', ' or ')
    expression = re.sub(r'!(?!=)', ' not ', expression).strip()
    expression = re.sub(r'\btrue\b', 'True', expression)
    expression = re.sub(r'\bfalse\b', 'False', expression)
    tree = ast.parse(expression, mode='eval')
    allowed = (ast.Expression, ast.BoolOp, ast.And, ast.Or, ast.UnaryOp, ast.Not,
               ast.Compare, ast.Eq, ast.NotEq, ast.Constant, ast.Load)
    require(all(isinstance(node, allowed) for node in ast.walk(tree)), 'unsupported release guard expression')
    result = bool(eval(compile(tree, '<release guard>', 'eval'), {'__builtins__': {}}, {}))
    return result and (bool(explicit_status) or success)


def permission(block, name, value):
    return re.search(r'\b' + re.escape(name) + r':\s*' + re.escape(value) + r'\b', block) is not None


def inherited_permission(block, header, name, value):
    return permission(block if re.search(r'^    permissions:', block, re.M) else header, name, value)


def checked_source(block):
    require(scalar(block, 'source_sha') == '${{ needs.identity.outputs.source_sha }}', 'producer must use the validated source SHA')


def check_entry(app, source):
    header = source.split('\njobs:\n', 1)[0]
    expected_events = {'workflow_dispatch'} if app == 'www' else {'push', 'workflow_dispatch'}
    require(events(header) == expected_events and 'default: false' in header
            and (app == 'www' or f"tags: ['{app}-v*']" in header),
            app + ' must expose only its own tags and explicit publication intent')
    require(f'release-{app}-${{{{ inputs.tag || github.ref_name }}}}-' in header
            and 'cancel-in-progress: false' in header and not permission(header, 'contents', 'write'),
            app + ' publication retries must serialize without global write permission')
    workflow = jobs(source)
    publisher = 'publish-' + app
    producers = ({'static'} if app in ('app', 'www') else {'android', 'ios'} if app == 'mobile'
                 else {('desktop-' if app == 'desktop' else 'native-') + target for target in TARGETS})
    composed = {'compose-' + target for target in TARGETS} if app == 'cli' else set()
    optional = ({'deploy'} if app in ('core', 'app', 'www') else set()) | ({'npm'} if app == 'cli' else set())
    require(set(workflow) == {'identity', 'collect', publisher} | producers | composed | optional,
            app + ' release has foreign or missing producers/consumers')
    identity = workflow['identity']
    require(not needs(identity) and f'scripts/release-entry.py --app {app}' in identity
            and 'fetch-depth: 0' in identity and permission(identity, 'actions', 'read')
            and 'GH_TOKEN: ${{ github.token }}' in identity,
            app + ' identity must verify exact tag/source and CI with read access')
    for name, output in (('app', 'app'), ('tag', 'tag'), ('publish', 'publish'), ('source_sha', 'source_commit')):
        require(scalar(identity, name) == '${{ steps.plan.outputs.' + output + ' }}', 'release identity output differs')
    if app == 'www':
        require('RELEASE_TAG: ${{ inputs.tag }}' in identity and 'PUBLISH: ${{ inputs.publish }}' in identity,
                'WWW publication must use the explicit inputs of its manual run')
    else:
        require('RELEASE_TAG: ${{ inputs.tag || (github.ref_type' in identity
                and 'PUBLISH: ${{ github.event_name == \'push\' || inputs.publish }}' in identity,
                'tag push and manual publication intent must reach the identity validator')
    for producer in producers | composed:
        block = workflow[producer]
        expected = {'identity', producer.replace('compose-', 'native-')} if producer in composed else {'identity'}
        require(needs(block) == expected and not guard(block), producer + ' must depend only on its own source/inputs')
        if producer != 'static':
            checked_source(block)
        if producer.startswith('native-'):
            require('uses: ./.github/workflows/release-native.yml' in block and scalar(block, 'app') == app,
                    'native producer must build its own application')
            require(scalar(block, 'target') == TARGETS[producer.removeprefix('native-')], 'native target differs')
        elif producer.startswith('compose-'):
            native = producer.replace('compose-', 'native-')
            require('uses: ./.github/workflows/release-compose.yml' in block
                    and scalar(block, 'native_artifact_id') == '${{ needs.' + native + '.outputs.artifact_id }}',
                    'CLI composition must consume its exact native artifact ID')
            require(inherited_permission(block, header, 'actions', 'read'), 'CLI caller must pass dependency CI read access')
        elif producer.startswith('desktop-'):
            require('uses: ./.github/workflows/release-desktop.yml' in block
                    and scalar(block, 'runtime_tag') == '${{ needs.identity.outputs.runtime_tag }}',
                    'Desktop must consume its pinned CLI runtime tag')
            require(inherited_permission(block, header, 'actions', 'read'), 'Desktop caller must pass dependency CI read access')
        elif producer in ('android', 'ios'):
            if producer == 'android':
                require(scalar(workflow['identity'], 'android_signed') == '${{ steps.plan.outputs.android_signed }}'
                        and "publish: ${{ needs.identity.outputs.publish == 'true' }}" in block
                        and "android_signed: ${{ needs.identity.outputs.android_signed == 'true' }}" in block
                        and 'ANDROID_SIGNING_CONFIGURED:' in workflow['identity']
                        and 'vars.ANDROID_CERTIFICATE_SHA256' in workflow['identity'],
                        'Android publication must propagate signing state and an independent certificate pin')
            helper = 'release-apps.yml' if producer == 'android' else 'release-ios.yml'
            require('uses: ./.github/workflows/' + helper in block
                    and scalar(block, 'version') == '${{ needs.identity.outputs.version }}', 'Mobile producer identity differs')
        else:
            require(f'scripts/release.py component {app}' in block
                    and "ref: '${{ needs.identity.outputs.source_sha }}'" in block,
                    'static producer must build only its own validated source')
        if producer in ('native-macos', 'compose-macos', 'desktop-macos', 'ios'):
            hosted = 'macos-26' if producer == 'ios' else 'macos-15'
            require("endsWith(github.triggering_actor, '[bot]') && contains(needs.identity.outputs.version, '-hourly.') && '"
                    + hosted + "'" in block,
                    producer + ' must keep automatic Hourly releases on GitHub Hosted ' + hosted)
        if producer in ('native-macos', 'desktop-macos', 'ios'):
            require("local_macos_url: ${{ github.event_name == 'workflow_dispatch' && inputs.macos_mode == 'local-upload' && !(endsWith(github.triggering_actor, '[bot]') && contains(needs.identity.outputs.version, '-hourly.')) && inputs.local_macos_url || '' }}" in block
                    and "local_macos_sha256: ${{ github.event_name == 'workflow_dispatch' && inputs.macos_mode == 'local-upload' && !(endsWith(github.triggering_actor, '[bot]') && contains(needs.identity.outputs.version, '-hourly.')) && inputs.local_macos_sha256 || '' }}" in block,
                    producer + ' must gate local_macos_url/sha256 to manual non-bot local-upload dispatches')
    inventory = composed or producers
    collect = workflow['collect']
    require(needs(collect) == {'identity', *inventory} and not guard(collect)
            and 'uses: ./.github/workflows/release-collect.yml' in collect and scalar(collect, 'app') == app,
            'collection must wait for every producer in its application only')
    checked_source(collect)
    require(inherited_permission(collect, header, 'actions', 'read'), 'collector caller must pass artifact read access')
    ids = scalar(collect, 'artifact_ids').split(',')
    require(len(ids) == len(inventory) and set(ids) == {'${{ needs.' + name + '.outputs.artifact_id }}' for name in inventory},
            'collection must pass every exact immutable producer artifact ID once')
    publish = workflow[publisher]
    require(needs(publish) == {'identity', 'collect'} and 'uses: ./.github/workflows/release-publish.yml' in publish
            and scalar(publish, 'app') == app and scalar(publish, 'tag') == '${{ needs.identity.outputs.tag }}'
            and scalar(publish, 'artifact_id') == '${{ needs.collect.outputs.artifact_id }}'
            and permission(publish, 'attestations', 'write') and permission(publish, 'id-token', 'write')
            and permission(publish, 'contents', 'write') and permission(publish, 'actions', 'read'),
            'publisher must consume the collected immutable artifact for this exact tag')
    good = {'identity': 'success', 'collect': 'success'}
    require(evaluate(guard(publish), good) and not evaluate(guard(publish), good, publishing=False)
            and not evaluate(guard(publish), good, cancelled=True), 'publication must require explicit intent and successful collection')
    for state in ('failure', 'cancelled', 'skipped', 'missing'):
        for name in good:
            require(not evaluate(guard(publish), good | {name: state}), 'incomplete release can be published')
    for name, block in workflow.items():
        if name != publisher:
            require(not permission(block, 'contents', 'write'), 'only the complete publisher may write release assets')
        if name != 'deploy':
            require(not permission(block, 'actions', 'write') and 'gh workflow run' not in block
                    and 'release-dispatch.py' not in block and 'scripts/deploy' not in block,
                    'release jobs outside deployment must not dispatch more workflows')
    for consumer in optional:
        block = workflow[consumer]
        required = {'identity', publisher} | ({'collect'} if consumer == 'npm' else set())
        require(needs(block) == required, 'consumer must wait for its own complete publication')
        good = {name: 'success' for name in required}
        require(evaluate(guard(block), good), 'completed publication cannot run its consumer')
        for dependency in required:
            for state in ('failure', 'cancelled', 'skipped'):
                require(not evaluate(guard(block), good | {dependency: state}),
                        'build-only or failed publication must not run consumers')
        if consumer == 'deploy':
            require('uses: ./.github/workflows/release-deploy.yml' in block and scalar(block, 'app') == app
                    and scalar(block, 'tag') == '${{ needs.identity.outputs.tag }}' and permission(block, 'actions', 'write'),
                    'only a published Core/App/www release may deploy its matching service')
            checked_source(block)
        else:
            require('uses: ./.github/workflows/npm-publish.yml' in block
                    and scalar(block, 'artifact_id') == '${{ needs.collect.outputs.npm_artifact_id }}'
                    and scalar(block, 'tag') == '${{ needs.identity.outputs.tag }}'
                    and scalar(block, 'publish') == 'true' and permission(block, 'id-token', 'write'),
                    'npm must use the CLI collector artifact and retain OIDC')


def check_helpers(helpers):
    for name, source in helpers.items():
        require('workflow_call:' in source, name + ' must remain reusable')
        if name != 'npm-publish.yml':
            require('workflow_dispatch:' not in source and '  push:' not in source, 'release helpers must not become entrypoints')
        if name != 'release-publish.yml':
            require(not permission(source, 'contents', 'write'), 'only the publisher may write releases')
        require('continue-on-error:' not in source, 'a failed release producer must fail its caller')
        if name in ('release-native.yml', 'release-compose.yml', 'release-desktop.yml', 'release-apps.yml', 'release-ios.yml', 'release-collect.yml'):
            outputs = re.findall(r'jobs\.([a-z][a-z0-9-]*)\.outputs\.artifact_id', source.split('\njobs:\n', 1)[0])
            require(len(outputs) == 1 and outputs[0] in jobs(source), 'reusable artifact output must name its real producer job')
            producer = jobs(source)[outputs[0]]
            require(scalar(producer, 'artifact_id') == '${{ steps.upload.outputs.artifact-id }}'
                    and 'id: upload\n' in producer and 'if-no-files-found: error' in producer,
                    'caller artifact ID must come from the successful upload step')
        for block in source.split('actions/download-artifact@')[1:]:
            step = block.split('      - ', 1)[0]
            require('artifact-ids:' in step and not re.search(r'^          (?:pattern|name):', step, re.M),
                    name + ' must download artifacts by immutable ID')
    ios = helpers['release-ios.yml']
    require('actions/cache/save@' not in ios and 'actions/cache@' not in ios,
            'iOS release jobs must keep GitHub Actions caches read-only')
    cache = ios.split('uses: ./.github/actions/ios-compilation-cache-key', 1)[-1].split('pnpm install', 1)[0]
    require("runner.environment == 'github-hosted'" in cache and 'actions/cache/restore@' in cache
            and 'key: ${{ steps.xcode-cas-key.outputs.key }}' in cache and 'restore-keys:' not in cache
            and "steps.xcode-cas.outputs.cache-hit == 'true' && steps.xcode-cas-key.outputs.path || ''" in ios,
            'only hosted iOS archives with an exact compilation cache hit may enable reuse')
    collect = helpers['release-collect.yml']
    require('artifact-ids: ${{ inputs.artifact_ids }}' in collect
            and 'ref: \'${{ inputs.source_sha }}\'' in collect
            and 'scripts/release.py collect --app "$RELEASE_APP"' in collect
            and 'test "$(git rev-parse HEAD)" = "$SOURCE_SHA"' in collect,
            'collection must audit exact source/artifacts without rebuilding')
    require(permission(collect.split('\njobs:\n', 1)[0], 'actions', 'read'), 'collector helper must retain artifact read permission')
    require(scalar(jobs(collect)['collect'], 'npm_artifact_id') == '${{ steps.npm.outputs.artifact-id }}',
            'npm artifact output must name its real immutable upload')
    require("if: inputs.app == 'cli'" in collect and 'npm-package-${{ inputs.source_sha }}-${{ github.run_attempt }}' in collect,
            'npm artifacts must belong to the original CLI collector attempt')
    android = helpers['release-apps.yml']
    android_header = android.split('\njobs:\n', 1)[0]
    require("internal_version_code: {type: string, default: ''}" in android_header,
            'Android helper must expose optional string internal_version_code defaulting to empty')
    internal_ref = 'leaperone/vibeface/.github/workflows/release-mobile-test.yml@refs/heads/main'
    require('scripts/mobile_test.py android' in android and android.index('Reject untrusted internal builds') < android.index('uses: actions/checkout@')
            and android.index('scripts/run-delivery-live.py --verify-source-commit')
            < android.index('scripts/mobile_test.py android') < android.index('npx expo prebuild'),
            'verify the source before stamping an internal build')
    sign_step = android.split('      - name: Sign and verify the release APK\n', 1)
    require(len(sign_step) == 2, 'missing Android release signing step')
    sign_body = sign_step[1].split('      - name:', 1)[0]
    sign_guard = guard(sign_body, indent=8)
    require('        id: sign\n' in sign_body and bool(sign_guard), 'Android signing step must have id and guard')
    base_internal = {
        'inputs.publish': False,
        'inputs.android_signed': True,
        'inputs.internal_version_code': '61622400',
        'github.event_name': 'workflow_dispatch',
        'github.workflow_ref': internal_ref,
        'github.ref': 'refs/heads/main',
        'inputs.source_sha': 'a' * 40,
        'github.sha': 'a' * 40,
    }
    require(evaluate(sign_guard, context=base_internal),
            'internal controlled Android signing must run for verified official main test dispatch')
    for mutation in (
        {'inputs.publish': True},
        {'inputs.android_signed': False},
        {'github.event_name': 'push'},
        {'github.workflow_ref': 'leaperone/vibeface/.github/workflows/release-mobile.yml@refs/heads/main'},
        {'github.workflow_ref': 'fork/vibeface/.github/workflows/release-mobile-test.yml@refs/heads/main'},
        {'github.workflow_ref': 'leaperone/vibeface/.github/workflows/release-mobile-test.yml@refs/heads/feature'},
        {'github.ref': 'refs/heads/feature'},
        {'inputs.source_sha': 'b' * 40},
    ):
        require(not evaluate(sign_guard, context=base_internal | mutation),
                'unauthorized internal Android signing context was accepted')
    for publish_flag in (True, False):
        for signed_flag in (True, False):
            normal_ctx = base_internal | {
                'inputs.publish': publish_flag,
                'inputs.android_signed': signed_flag,
                'inputs.internal_version_code': '',
                'github.workflow_ref': 'leaperone/vibeface/.github/workflows/release-mobile.yml@refs/tags/mobile-v0.0.1',
                'github.ref': 'refs/tags/mobile-v0.0.1',
            }
            require(evaluate(sign_guard, context=normal_ctx) == (publish_flag and signed_flag),
                    'normal Android signing behavior must sign only when publish and android_signed are both true')
    require(not evaluate(sign_guard, context=base_internal | {'inputs.internal_version_code': ''}),
            'normal build-only must never sign even on main')
    require('scripts/android_signing.py' in sign_body
            and 'vars.ANDROID_CERTIFICATE_SHA256' in sign_body
            and android.index('scripts/android_signing.py') < android.index('scripts/release.py mobile-provenance'),
            'sign final Android bytes before checksums and provenance')
    package_step = android.split('      - name: Package APK and checksum\n', 1)
    require(len(package_step) == 2, 'missing Android packaging step')
    package_body = package_step[1].split('      - ', 1)[0]
    require('SIGNED_STEP_OUTCOME: ${{ steps.sign.outcome }}' in package_body
            and 'if [[ "$SIGNED_STEP_OUTCOME" != "success" ]]; then' in package_body
            and 'test -z "$INTERNAL_VERSION_CODE"' in package_body,
            'Android packaging must not overwrite signed APK bytes when publish=false internal signing ran')
    publish = helpers['release-publish.yml']
    require('artifact-ids: ${{ inputs.artifact_id }}' in publish and 'fetch-depth: 0' in publish
            and "ref: '${{ inputs.tag }}'" in publish and permission(publish, 'actions', 'read')
            and publish.count('GH_TOKEN: ${{ github.token }}') == 2
            and 'scripts/release.py plan --app "$RELEASE_APP" --tag "$RELEASE_TAG" --require-main --publish' in publish
            and 'scripts/release.py publish "$RELEASE_APP" .artifacts/release' in publish,
            'publisher must recheck exact tag/CI and publish only audited bytes')
    verify_android = publish.split('      - name: Verify the final Android signer before publication\n', 1)
    require(len(verify_android) == 2, 'missing final Android signer verification step')
    verify_android_body = verify_android[1].split('      - name:', 1)[0]
    require("        if: inputs.app == 'mobile' && vars.ANDROID_CERTIFICATE_SHA256 != ''\n" in verify_android_body
            and 'scripts/android_signing.py .artifacts/release/*-android.apk' in verify_android_body
            and 'vars.ANDROID_CERTIFICATE_SHA256' in verify_android_body,
            'verify final Android signer when certificate pin is configured')
    require(permission(publish, 'attestations', 'write') and permission(publish, 'id-token', 'write')
            and re.search(r'uses: actions/attest@[0-9a-f]{40} ', publish)
            and 'subject-path: .artifacts/release/release.json' in publish
            and 'scripts/android_signing.py .artifacts/release/*-android.apk' in publish
            and publish.index('scripts/android_signing.py') < publish.index('uses: actions/attest@')
            and 'scripts/release.py verify-local' in publish
            and publish.index('scripts/release.py verify-local') < publish.index('uses: actions/attest@')
            < publish.index('scripts/release.py publish '), 'require provenance before publication')
    for name in ('release-native.yml', 'release-desktop.yml', 'release-ios.yml'):
        text = helpers[name]
        require('scripts/ingest-local-macos.py' in text
                and '--url "$LOCAL_MACOS_URL"' in text
                and '--sha256 "$LOCAL_MACOS_SHA256"' in text,
                name + ' must verify local macOS bundles via ingest-local-macos.py with url and sha256')
    compose = helpers['release-compose.yml']
    require('scripts/release.py manifest cli .artifacts/release' in compose
            and 'embedded Core file mismatch' in compose
            and 'embedded App file mismatch' in compose,
            'local_prebuilt compose must verify embedded Core/App digests and write release.json')
    for app in ('core', 'app'):
        require(f'dependency --app cli --dependency {app} --target "$TARGET"' in compose,
                'CLI composition must resolve exact Core and App release pins')
    for name in ('release-compose.yml', 'release-desktop.yml'):
        require(permission(helpers[name], 'actions', 'read') and 'GH_TOKEN: ${{ github.token }}' in helpers[name],
                'dependency resolution requires its exact source CI read access')
    desktop = helpers['release-desktop.yml']
    require('dependency --app desktop --dependency cli --target "$TARGET"' in desktop
            and 'releases/desktop.json' in desktop and 'RUNTIME_TAG: ${{ inputs.runtime_tag }}' in desktop,
            'Desktop must verify the pinned CLI release before packaging')
    deploy = helpers['release-deploy.yml']
    require('scripts/release-dispatch.py --app "$RELEASE_APP" --tag "$RELEASE_TAG"' in deploy
            and permission(deploy, 'actions', 'write') and 'GH_TOKEN: ${{ github.token }}' in deploy,
            'automatic deployment must reconcile and wait for the exact dispatch')
    npm = helpers['npm-publish.yml']
    require(permission(npm, 'id-token', 'write') and permission(npm, 'actions', 'read')
            and 'artifact-ids: ${{ steps.artifact.outputs.artifact_id }}' in npm
            and 'run-id: ${{ steps.artifact.outputs.run_id }}' in npm
            and 'scripts/release.py plan --app cli --tag "$RELEASE_TAG" --require-main --publish' in npm
            and 'node scripts/publish-npm.mjs artifact' in npm and 'node scripts/publish-npm.mjs publish' in npm
            and 'parseReleaseTag(process.env.RELEASE_TAG)' in npm and 'npmDistTag(parsed.channel)' in npm
            and './scripts/release-contract.mjs' in npm,
            'npm must preserve CLI provenance, original artifacts, OIDC and reconciliation')


def coordinator_job(source, name, group, command):
    workflow = jobs(source)
    require(set(workflow) == {name} and 'cancel-in-progress: false' in source and f'group: {group}\n' in source,
            'independent coordinator must keep one serial non-cancelling writer')
    block = workflow[name]
    require(permission(block, 'contents', 'write') and permission(block, 'actions', 'write')
            and 'GH_TOKEN: ${{ github.token }}' in block and 'fetch-depth: 0' in block
            and 'ref: main' in block and command in (line.strip() for line in block.splitlines()),
            'coordinator source, scope or permissions differ')
    app_match = re.search(r'^      - id: release-app\n(?P<body>.*?)(?=^      - |\Z)', block, re.M | re.S)
    require(app_match is not None, 'coordinator must mint the release App token')
    app_step = app_match.group(0)
    require(re.search(r'^        uses: actions/create-github-app-token@[0-9a-f]{40}(?:\s+# v[0-9]+\.[0-9]+\.[0-9]+)?$', app_step, re.M)
            and 'app-id: ${{ vars.VIBEFACE_RELEASE_APP_ID }}' in app_step
            and 'private-key: ${{ secrets.VIBEFACE_RELEASE_APP_PRIVATE_KEY }}' in app_step
            and 'permission-contents: write' in app_step
            and 'permission-workflows: write' in app_step
            and block.index(app_step) < block.index(command),
            'coordinator must mint a pinned release App token before publishing')
    require('RELEASE_TAG_TOKEN: ${{ steps.release-app.outputs.token }}' in block,
            'coordinator must pass the release App token to the tagger')
    return block


def check_mobile_test(source):
    flow = jobs(source)
    require(events(source) == {'workflow_dispatch'} and set(flow) == {'source', 'android', 'testflight'}
            and 'contents: write' not in source and 'cancel-in-progress: false' in source
            and 'secrets: inherit' not in source and 'continue-on-error' not in source,
            'Mobile tests must be manually dispatched, serialized and independent of publication')
    require(guard(flow['source']) == "github.repository == 'leaperone/vibeface' && github.ref == 'refs/heads/main'"
            and 'scripts/mobile_test.py plan' in flow['source'] and needs(flow['android']) == {'source'}
            and scalar(flow['android'], 'android_signed') == 'true'
            and scalar(flow['android'], 'publish') == 'false'
            and scalar(flow['android'], 'internal_version_code') == '${{ needs.source.outputs.code }}'
            and scalar(flow['android'], 'source_sha') == '${{ github.sha }}',
            'Mobile tests require the trusted source and signed Android output')
    ios = flow['testflight']
    require(needs(ios) == {'source', 'android'} and not guard(ios)
            and scalar(ios, 'environment', indent=4) == 'mobile-internal'
            and 'upload-artifact' not in ios and 'scripts/testflight.py deliver' in ios
            and ios.index('scripts/testflight.py plan') < ios.index('scripts/build-ios.sh')
            < ios.index('scripts/verify-ios-ipa.py') < ios.index('scripts/testflight.py deliver'),
            'TestFlight must follow the verified export and never publish the IPA')


def check_hourly(source):
    require(events(source) == {'schedule', 'workflow_run', 'workflow_dispatch'}
            and re.findall(r"^    - cron: '([^']+)'$", source, re.M) == ['17 * * * *', '47 * * * *']
            and "workflows: ['CI / Core']" in source and 'types: [completed]' in source and 'branches: [main]' in source,
            'Core coordinator must preserve the hourly schedule and completed main CI trigger')
    block = coordinator_job(source, 'hourly', 'independent-hourly-releases', 'python3 -B scripts/hourly.py')
    for ref in ('refs/heads/main', 'refs/heads/other'):
        for event in ('schedule', 'workflow_dispatch', 'workflow_run'):
            for origin in ('push', 'pull_request'):
                for conclusion in ('success', 'failure', 'cancelled', 'skipped'):
                    context = {'github.ref': ref, 'github.event_name': event,
                               'github.event.workflow_run.event': origin, 'github.event.workflow_run.conclusion': conclusion}
                    expected = ref == 'refs/heads/main' and (event != 'workflow_run' or (origin == 'push' and conclusion == 'success'))
                    require(evaluate(guard(block), context=context) == expected,
                            'coordinator must reject failed/fork CI and non-main execution')


def check_daily(source):
    require(events(source) == {'schedule', 'workflow_dispatch', 'workflow_run'}
            and "workflows: ['Release / Core Hourly']" in source and 'types: [completed]' in source and 'branches: [main]' in source
            and re.findall(r"^    - cron: '([^']+)'\n      timezone: ([^\n]+)$", source, re.M)
            == [('0 18 * * *', 'America/Los_Angeles')]
            and source.count('cron:') == 1,
            'client coordinator must run at 18:00 America/Los_Angeles or by manual dispatch')
    block = coordinator_job(source, 'clients', 'independent-daily-client-releases', 'python3 -B scripts/hourly.py --clients')
    for ref in ('refs/heads/main', 'refs/heads/other'):
        for event in ('schedule', 'workflow_run', 'workflow_dispatch'):
            for conclusion in ('success', 'failure', 'skipped', 'cancelled'):
                context = {'github.ref': ref, 'github.event_name': event, 'github.event.workflow_run.conclusion': conclusion}
                expected = ref == 'refs/heads/main' and (event != 'workflow_run' or conclusion == 'success')
                require(evaluate(guard(block), context=context) == expected,
                        'client coordinator must reject non-main runs and unsuccessful wakeups')


def check_deployment(source, entries):
    workflow = jobs(source)
    require('  workflow_call:' in source and 'workflow_dispatch:' not in source and '  push:' not in source,
            'deployment implementation must only be called by a purpose-specific entry')
    require('contents: write' not in source and 'repository_dispatch' not in source,
            'deployment must not publish or dispatch another repository')
    require('group: vibeface-official-deployments' in source and 'cancel-in-progress: false' in source
            and 'fail-fast: true' in source and 'max-parallel: 1' in source,
            'shared deployment state must retain its single global lock and fail-closed serial service matrix')
    require(set(entries) == {'node', 'app', 'www'}, 'missing a fixed deployment entry')
    for service, entry in entries.items():
        require('  workflow_dispatch:' in entry and '  workflow_call:' not in entry
                and '  push:' not in entry and 'schedule:' not in entry,
                'deployment entries must be explicitly dispatched')
        require(set(jobs(entry)) == {'deploy'}
                and 'uses: ./.github/workflows/deploy-services.yml' in entry
                and f'      service: {service}\n' in entry
                and '      tag: ${{ inputs.tag }}' in entry
                and '      apply: ${{ inputs.apply }}' in entry
                and '    secrets: inherit' in entry,
                'deployment entry must bind the exact target and pass explicit tag and intent')
        header = entry.split('\njobs:\n', 1)[0]
        require('service:' not in header and 'options:' not in header
                and 'default: false' in header and 'type: boolean' in header
                and 'run-name:' in header and 'concurrency:' not in entry
                and 'contents: write' not in entry,
                'deployment entry must not select targets, default to apply or deadlock its callee')
    gate = guard(workflow['plan'])
    for branch in ('refs/heads/main', 'refs/heads/feature', 'refs/tags/cli-v0.0.1'):
        for apply in (True, False):
            expression = gate.replace('github.ref', repr(branch)).replace('inputs.apply', repr(apply))
            require(evaluate(expression, {}) == (branch == 'refs/heads/main' or not apply),
                    'deployment activation must require main; branches may only validate')
    activate = source.split('      - name: Activate the pinned container on the configured host', 1)
    require(len(activate) == 2 and re.search(r'^        if: inputs\.apply$', activate[1], re.M),
            'production activation must be disabled for validation runs')
    containers = workflow['containers']
    require(not guard(containers) and needs(containers) == {'plan'},
            'validation and apply must both run the planned container job')
    require(scalar(containers, 'environment', indent=4)
            == "${{ inputs.apply && format('vibeface-{0}', matrix.service) || 'vibeface-validation' }}",
            'validation must not use a production environment')
    rehearsal = source.split('      - name: Rehearse the Core activation on this runner', 1)
    require(len(rehearsal) == 2 and rehearsal[1].index('deploy-run.py rehearse') < rehearsal[1].index('deploy-run.py activate'),
            'the Core activation must be rehearsed before the host activation')
    step = rehearsal[1].split('      - name:', 1)[0]
    require("        if: matrix.service == 'node'\n" in step and step.count('if:') == 1
            and 'continue-on-error' not in step, 'every Core deployment must pass the rehearsal')
    predecessor = rehearsal[0].split('      - name: Resolve the Node rehearsal predecessor on the configured host', 1)
    require(len(predecessor) == 2, 'Node apply must resolve the configured host predecessor before rehearsal')
    capture, after_capture = predecessor[1].split('      - name:', 1)
    require("        if: inputs.apply && matrix.service == 'node'\n" in capture
            and capture.count('if:') == 1 and 'continue-on-error' not in capture
            and scalar(capture, 'run', indent=8)
            == 'python3 -B scripts/deploy-run.py node-origin --output .artifacts/node-rehearsal-origin.json'
            and 'deploy-run.py build' not in predecessor[0] and 'deploy-run.py build' in after_capture,
            'only Node apply may resolve the predecessor, and it must do so before packaging')
    script = '''        run: |
          args=(--output .artifacts/deploy)
          if [[ "$APPLY" == "true" ]]; then
            args+=(--origin .artifacts/node-rehearsal-origin.json)
          fi
          sudo --preserve-env=GH_TOKEN,NODE_SCHEMA_APPROVAL python3 -B scripts/deploy-run.py rehearse "${args[@]}"'''
    require(scalar(step, 'NODE_SCHEMA_APPROVAL', indent=10) == '${{ inputs.schema_approval }}'
            and scalar(activate[1], 'NODE_SCHEMA_APPROVAL', indent=10) == '${{ inputs.schema_approval }}'
            and scalar(step, 'APPLY', indent=10) == '${{ inputs.apply }}'
            and step.partition('\n        run:')[2].rstrip() == script.removeprefix('        run:'),
            'Node apply must rehearse the captured predecessor')



def upload_names(source, app):
    result = []
    for block in source.split('actions/upload-artifact@')[1:]:
        name = scalar(block.split('      - ', 1)[0], 'name', indent=10)
        for expression in ('${{ inputs.app }}', '${{ needs.identity.outputs.app }}'):
            name = name.replace(expression, app)
        for expression in ('${{ inputs.source_sha }}', '${{ needs.identity.outputs.source_sha }}'):
            name = name.replace(expression, '<source>')
        result.append(name)
    return result


def check_artifact_names(entries, helpers):
    for app, source in entries.items():
        collected = set(upload_names(helpers['release-collect.yml'], app))
        producers = upload_names(source, app)
        for name, helper in helpers.items():
            if name != 'release-collect.yml':
                producers.extend(upload_names(helper, app))
        require(not collected.intersection(producers),
                app + ' producer and collector artifact names must be distinct')


def check_all(entries, helpers, hourly, daily, deployment, deployment_entries):
    require(set(entries) == set(ENTRIES), 'missing independent release entry')
    for app, source in entries.items():
        check_entry(app, source)
    check_helpers(helpers)
    check_artifact_names(entries, helpers)
    check_hourly(hourly)
    check_daily(daily)
    check_deployment(deployment, deployment_entries)


def self_test(entries, helpers, hourly, daily, deployment, deployment_entries):
    checked = 0

    def rejects(action):
        nonlocal checked
        try:
            action()
        except (ValueError, KeyError, SyntaxError):
            checked += 1
        else:
            raise AssertionError('unsafe release workflow was accepted')

    colliding = entries['app'].replace('name: app-static-', 'name: app-release-', 1)
    require(colliding != entries['app'], 'App artifact collision mutation did not reach its producer')
    rejects(lambda: check_all(entries | {'app': colliding}, helpers, hourly, daily, deployment, deployment_entries))
    colliding = helpers['release-collect.yml'].replace('name: ${{ inputs.app }}-release-', 'name: app-static-', 1)
    require(colliding != helpers['release-collect.yml'], 'artifact collision mutation did not reach the collector')
    rejects(lambda: check_all(entries, helpers | {'release-collect.yml': colliding}, hourly, daily, deployment, deployment_entries))

    for app, source in entries.items():
        first = ('compose-macos' if app == 'cli' else 'native-macos' if app == 'core'
                 else 'desktop-macos' if app == 'desktop' else 'android' if app == 'mobile' else 'static')
        trigger_mutation = (('on:\n', "on:\n  push:\n    tags: ['www-v*']\n") if app == 'www'
                            else (f"tags: ['{app}-v*']", "tags: ['foreign-v*']"))
        for before, after in (
            trigger_mutation,
            (f'--app {app}', '--app unknown'),
            ('fetch-depth: 0', 'fetch-depth: 1'),
            ('if: needs.identity.outputs.publish == \'true\'', 'if: always()'),
            ('needs: [identity, collect]', 'needs: [identity]'),
            ('artifact_ids: ${{ needs.' + first + '.outputs.artifact_id }}', 'artifact_ids: arbitrary-name'),
            ('artifact_id: ${{ needs.collect.outputs.artifact_id }}', 'artifact_id: 123'),
            ('permissions: {contents: write, actions: read, id-token: write, attestations: write}', 'permissions: {contents: read, actions: read}'),
            ('attestations: write', 'attestations: none'),
            ('  actions: read\n', '  actions: none\n'),
            ('scripts/release-entry.py --app', 'scripts/release.py publish'),
        ):
            candidate = source.replace(before, after, 1)
            require(candidate != source, 'mutation did not reach ' + app + ': ' + before)
            rejects(lambda: check_entry(app, candidate))
        if app == 'mobile':
            for before, after in (
                ("publish: ${{ needs.identity.outputs.publish == 'true' }}", "publish: false"),
                ("android_signed: ${{ needs.identity.outputs.android_signed == 'true' }}", "android_signed: false"),
                ("android_signed: ${{ steps.plan.outputs.android_signed }}", "android_signed: false"),
                ("ANDROID_SIGNING_CONFIGURED:", "ANDROID_SIGNING_DISABLED:"),
                ("vars.ANDROID_CERTIFICATE_SHA256", "vars.OTHER"),
            ):
                candidate = source.replace(before, after, 1)
                require(candidate != source, 'mobile mutation did not reach ' + before)
                rejects(lambda candidate=candidate: check_entry(app, candidate))
        if app == 'cli':
            candidate = source.replace('needs: [identity, collect, publish-cli]', 'needs: [identity, collect]')
            rejects(lambda: check_entry(app, candidate))
        if app in ('core', 'app', 'www'):
            candidate = source.replace('needs: [identity, publish-' + app + ']', 'needs: [identity]')
            rejects(lambda: check_entry(app, candidate))
    for filename, before, after in (
        ('release-collect.yml', 'artifact-ids: ${{ inputs.artifact_ids }}', 'pattern: *'),
        ('release-collect.yml', 'scripts/release.py collect', 'scripts/release.py manifest'),
        ('release-collect.yml', 'actions: read', 'actions: none'),
        ('release-collect.yml', 'jobs.collect.outputs.artifact_id', 'jobs.missing.outputs.artifact_id'),
        ('release-collect.yml', 'steps.npm.outputs.artifact-id', 'steps.upload.outputs.artifact-id'),
        ('release-publish.yml', 'artifact-ids: ${{ inputs.artifact_id }}', 'name: mutable-name'),
        ('release-publish.yml', '--require-main --publish', '--publish'),
        ('release-apps.yml', "internal_version_code: {type: string, default: ''}", "internal_version_code: {type: string, default: '30000000'}"),
        ('release-apps.yml', 'scripts/mobile_test.py android', 'skip'),
        ('release-apps.yml', 'inputs.android_signed && (', 'true && ('),
        ('release-apps.yml', "(inputs.publish && inputs.internal_version_code == '')", "(inputs.internal_version_code == '')"),
        ('release-apps.yml', "(!inputs.publish && inputs.internal_version_code != ''", "(inputs.internal_version_code != ''"),
        ('release-apps.yml', "github.event_name == 'workflow_dispatch'", 'true'),
        ('release-apps.yml', "github.workflow_ref == 'leaperone/vibeface/.github/workflows/release-mobile-test.yml@refs/heads/main'", 'true'),
        ('release-apps.yml', "&& github.ref == 'refs/heads/main'", '&& true'),
        ('release-apps.yml', 'inputs.source_sha == github.sha', 'true'),
        ('release-apps.yml', 'vars.ANDROID_CERTIFICATE_SHA256', 'vars.OTHER'),
        ('release-apps.yml', 'scripts/android_signing.py', 'skip'),
        ('release-apps.yml', 'if [[ "$SIGNED_STEP_OUTCOME" != "success" ]]; then', 'if [[ "$PUBLISH" == false ]]; then'),
        ('release-publish.yml', "if: inputs.app == 'mobile' && vars.ANDROID_CERTIFICATE_SHA256 != ''", "if: inputs.app == 'mobile'"),
        ('release-publish.yml', "if: inputs.app == 'mobile' && vars.ANDROID_CERTIFICATE_SHA256 != ''", "if: false"),
        ('release-publish.yml', 'scripts/android_signing.py', 'skip'),
        ('release-publish.yml', 'scripts/release.py verify-local', 'skip'),
        ('release-publish.yml', 'subject-path: .artifacts/release/release.json', 'subject-path: other'),
        ('release-publish.yml', 'attestations: write', 'attestations: none'),
        ('release-publish.yml', 'GH_TOKEN: ${{ github.token }}', 'GH_TOKEN: empty'),
        ('release-compose.yml', '--dependency core', '--dependency app'),
        ('release-desktop.yml', '--dependency cli', '--dependency core'),
        ('release-desktop.yml', 'actions: read', 'actions: none'),
        ('release-deploy.yml', 'scripts/release-dispatch.py', 'scripts/dispatch-without-wait.py'),
        ('npm-publish.yml', 'parseReleaseTag(process.env.RELEASE_TAG)', 'parseReleaseTag("cli-v1.2.3")'),
        ('npm-publish.yml', 'npmDistTag(parsed.channel)', '"latest"'),
        ('npm-publish.yml', './scripts/release-contract.mjs', './scripts/unvalidated-channel.mjs'),
        ('npm-publish.yml', '--app cli', '--app app'),
        ('npm-publish.yml', 'id-token: write', 'id-token: none'),
        ('npm-publish.yml', 'run-id: ${{ steps.artifact.outputs.run_id }}', 'run-id: 123'),
        ('release-native.yml', 'scripts/ingest-local-macos.py', 'scripts/skip-ingest.py'),
        ('release-desktop.yml', '--sha256 "$LOCAL_MACOS_SHA256"', '--sha256 ""'),
        ('release-ios.yml', '--url "$LOCAL_MACOS_URL"', '--url ""'),
        ('release-ios.yml', 'actions/cache/restore@', 'actions/cache/save@'),
        ('release-ios.yml', "steps.xcode-cas.outputs.cache-hit == 'true'", 'true'),
        ('release-ios.yml', "runner.environment == 'github-hosted'", 'true'),
        ('release-ios.yml', 'key: ${{ steps.xcode-cas-key.outputs.key }}', 'key: generic'),
    ):
        candidate = helpers[filename].replace(before, after, 1)
        require(candidate != helpers[filename], 'helper mutation did not reach ' + filename)
        rejects(lambda: check_helpers(helpers | {filename: candidate}))
    for app, hosted in (('core', 'macos-15'), ('cli', 'macos-15'), ('desktop', 'macos-15'), ('mobile', 'macos-26')):
        candidate = entries[app].replace(f"&& '{hosted}'", "&& 'local-macos'", 1)
        require(candidate != entries[app], 'automatic Hourly runner mutation did not reach ' + app)
        rejects(lambda candidate=candidate, app=app: check_entry(app, candidate))
        candidate = entries[app].replace("inputs.macos_mode == 'local-upload' && !(endsWith(github.triggering_actor, '[bot]') && contains(needs.identity.outputs.version, '-hourly.')) && inputs.local_macos_url", 'true', 1)
        require(candidate != entries[app], 'local-upload guard mutation did not reach ' + app)
        rejects(lambda candidate=candidate, app=app: check_entry(app, candidate))
    for before, after in (
        ("cron: '17 * * * *'", "cron: '17 5 * * *'"),
        ("github.event.workflow_run.conclusion == 'success'", "github.event.workflow_run.conclusion != 'failure'"),
        ("github.event.workflow_run.event == 'push'", "github.event.workflow_run.event == 'pull_request'"),
        ("github.ref == 'refs/heads/main'", 'true'),
        ('cancel-in-progress: false', 'cancel-in-progress: true'),
        ('GH_TOKEN: ${{ github.token }}', 'GH_TOKEN: empty'),
    ):
        candidate = hourly.replace(before, after, 1)
        require(candidate != hourly, 'coordinator mutation did not reach its guard')
        rejects(lambda: check_hourly(candidate))
    for source, checker in ((hourly, check_hourly), (daily, check_daily)):
        app_step = re.search(r'^      - id: release-app\n.*?(?=^      - |\Z)', source, re.M | re.S)
        require(app_step is not None, 'coordinator release App mutation did not reach its step')
        mutations = (
            (app_step.group(0), ''),
            ('@fee1f7d63c2ff003460e3d139729b119787bc349', '@v2'),
            ('permission-workflows: write', 'permission-workflows: read'),
            ('GH_TOKEN: ${{ github.token }}', 'GH_TOKEN: ${{ steps.release-app.outputs.token }}'),
            ('RELEASE_TAG_TOKEN: ${{ steps.release-app.outputs.token }}', ''),
        )
        for before, after in mutations:
            candidate = source.replace(before, after, 1)
            require(candidate != source, 'release App coordinator mutation did not reach its target')
            rejects(lambda candidate=candidate, checker=checker: checker(candidate))
    for before, after in (
        ("cron: '0 18 * * *'", "cron: '0 * * * *'"),
        ('America/Los_Angeles', 'UTC'),
        ("github.event.workflow_run.conclusion == 'success'", "true"),
        ('  workflow_dispatch:\n', ''),
        ('on:\n', 'on:\n  push:\n'),
        ("github.ref == 'refs/heads/main'", 'true'),
        ("github.event_name == 'schedule'", 'true'),
        ('scripts/hourly.py --clients', 'scripts/hourly.py'),
    ):
        candidate = daily.replace(before, after, 1)
        require(candidate != daily, 'client schedule mutation did not reach its guard')
        rejects(lambda: check_daily(candidate))
    for candidate in (
        deployment.replace("github.ref == 'refs/heads/main' || !inputs.apply", 'true'),
        deployment.replace('fail-fast: true', 'fail-fast: false'),
        deployment.replace('  containers:\n    needs: plan', '  containers:\n    if: inputs.apply\n    needs: plan'),
        deployment.replace("environment: ${{ inputs.apply && format(", "environment: ${{ !inputs.apply && format("),
        deployment.replace('          sudo --preserve-env=', '          args=(--output .artifacts/deploy)\n          sudo --preserve-env='),

        deployment.replace('if: inputs.apply', 'if: always()'),
        deployment.replace('deploy-run.py rehearse', 'deploy-run.py self-test'),
        deployment.replace("if: matrix.service == 'node'", "if: matrix.service == 'node' && inputs.apply"),
        deployment.replace("if: inputs.apply && matrix.service == 'node'", "if: matrix.service == 'node'"),
        deployment.replace("if: inputs.apply && matrix.service == 'node'", "if: inputs.apply"),
        deployment.replace("deploy-run.py node-origin --output", "deploy-run.py node-origin --ignored-output"),
        deployment.replace("args+=(--origin .artifacts/node-rehearsal-origin.json)", "args+=(--output .artifacts/deploy)"),
        deployment.replace('if [[ "$APPLY" == "true" ]]', 'if [[ "$APPLY" == "false" ]]'),
        deployment.replace('deploy-run.py rehearse "${args[@]}"', 'deploy-run.py rehearse --output .artifacts/deploy'),
        deployment.replace('        run: python3 -B scripts/deploy-run.py node-origin',
                           '        continue-on-error: true\n        run: python3 -B scripts/deploy-run.py node-origin'),

    ):
        rejects(lambda: check_deployment(candidate, deployment_entries))
    for service, entry in deployment_entries.items():
        for candidate in (entry.replace('default: false', 'default: true'),
                          entry.replace('service: ' + service, 'service: invalid'),
                          entry + '\nconcurrency:\n  group: vibeface-official-deployments\n'):
            rejects(lambda: check_deployment(deployment, deployment_entries | {service: candidate}))
    print(f'Release workflow negative cases passed: {checked} invalid scopes, guards, pins, artifacts, permissions and deployment gates rejected')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--self-test', action='store_true')
    args = parser.parse_args()
    directory = ROOT / '.github/workflows'
    internal = (directory / 'release-mobile-test.yml').read_text()
    check_mobile_test(internal)
    entries = {app: (directory / filename).read_text() for app, filename in ENTRIES.items()}
    helpers = {filename: (directory / filename).read_text() for filename in HELPERS}
    hourly = (directory / 'hourly.yml').read_text()
    daily = (directory / 'daily.yml').read_text()
    deployment = (directory / 'deploy-services.yml').read_text()
    deployment_entries = {service: (directory / f'deploy-{service}.yml').read_text() for service in ('node', 'app', 'www')}
    check_all(entries, helpers, hourly, daily, deployment, deployment_entries)
    if args.self_test:
        self_test(entries, helpers, hourly, daily, deployment, deployment_entries)
        for before, after in [('workflow_dispatch:', 'push:'), ('refs/heads/main', 'refs/heads/test'),
                              ('publish: false', 'publish: true'), ('android_signed: true', 'android_signed: false'),
                              ('needs: [source, android]', 'needs: source'), ('environment: mobile-internal', 'environment: other')]:
            try:
                check_mobile_test(internal.replace(before, after))
            except ValueError:
                continue
            raise AssertionError('unsafe internal workflow accepted: ' + before)
        import runpy
        runpy.run_path(str(ROOT / 'scripts/release-entry.py'))['self_test']()
    print('Independent release DAG passed: six scopes, complete application manifests, exact artifact IDs, pinned dependencies and complete-only consumers')


if __name__ == '__main__':
    main()
