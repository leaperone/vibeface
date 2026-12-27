#!/usr/bin/env python3
"""Build, optionally sign/upload, and prepare dispatch args for a manual macOS release."""
import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.parse
import urllib.request

sys.dont_write_bytecode = True
import release_archive
import release_context
import release_format

MACOS_TARGET = 'aarch64-apple-darwin'


def resolve_workflow(app):
    release_format.require(app in ('core', 'cli', 'desktop', 'mobile'), f'unsupported macOS app: {app}')
    return release_format.WORKFLOWS[app]


def pack_flat_bundle(stage_dir, output_path):
    """Create a deterministic flat gzipped tarball of regular files inside stage_dir."""
    stage_dir = Path(stage_dir)
    output_path = Path(output_path)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    files = sorted(p for p in stage_dir.iterdir() if p.is_file() and not p.is_symlink())
    release_format.require(bool(files), 'stage directory contains no regular files')
    with output_path.open('wb') as raw:
        with gzip.GzipFile(filename='', fileobj=raw, mode='wb', mtime=0) as compressed:
            with tarfile.open(fileobj=compressed, mode='w') as tar:
                for path in files:
                    info = tarfile.TarInfo(name=path.name)
                    info.size = path.stat().st_size
                    info.mode = 0o644
                    info.mtime = 0
                    info.uid = info.gid = 0
                    info.uname = info.gname = ''
                    with path.open('rb') as handle:
                        tar.addfile(info, handle)
    sha = release_archive.digest(output_path)
    output_path.with_name(output_path.name + '.sha256').write_text(
        f'{sha}  {output_path.name}\n', encoding='utf-8', newline='\n'
    )
    return sha


def build_dispatch_command(app, tag, public_url, sha256, publish=False):
    workflow = resolve_workflow(app)
    release_format.require(re.fullmatch(r'[0-9a-f]{64}', sha256), 'invalid bundle SHA-256')
    parsed = urllib.parse.urlsplit(public_url)
    release_format.require(parsed.scheme == 'https' and bool(parsed.hostname),
                           'public URL must use https')
    return [
        'gh', 'workflow', 'run', workflow,
        '--ref', tag,
        '-f', f'tag={tag}',
        '-F', f'publish={"true" if publish else "false"}',
        '-f', 'macos_mode=local-upload',
        '-f', f'local_macos_url={public_url}',
        '-f', f'local_macos_sha256={sha256}',
    ]


def _resolve_signing_identity(explicit=None, explicit_team=None):
    if explicit:
        return explicit, explicit_team
    out = subprocess.check_output(
        ['security', 'find-identity', '-v', '-p', 'codesigning'],
        text=True,
    )
    matches = []
    for line in out.splitlines():
        if '"Developer ID Application:' in line:
            parts = line.strip().split()
            if len(parts) >= 2:
                team_match = re.search(r'\(([A-Z0-9]{10})\)\s*"?\s*$', line)
                matches.append((parts[1], team_match.group(1) if team_match else None))
    release_format.require(len(matches) == 1,
                           f'expected exactly one Developer ID Application identity, found {len(matches)}; pass --identity')
    identity, parsed_team = matches[0]
    return identity, explicit_team or parsed_team


def _sign_and_notarize_binary(binary, identity, notary_profile=None,
                              notary_key=None, notary_key_id=None, notary_issuer=None):
    subprocess.check_call([
        'codesign', '--force', '--options', 'runtime', '--timestamp',
        '--identifier', 'cn.leaperone.vibeface', '--sign', identity, str(binary),
    ])
    subprocess.check_call(['codesign', '--verify', '--strict', str(binary)])
    if notary_profile or (notary_key and notary_key_id and notary_issuer):
        with tempfile.TemporaryDirectory(prefix='vibeface-notary-') as tmp:
            zip_path = Path(tmp) / 'binary.zip'
            subprocess.check_call(['ditto', '-c', '-k', '--keepParent', str(binary), str(zip_path)])
            cmd = ['xcrun', 'notarytool', 'submit', str(zip_path), '--wait', '--timeout', '30m',
                   '--output-format', 'json']
            if notary_profile:
                cmd.extend(['--keychain-profile', notary_profile])
            else:
                cmd.extend(['--key', str(notary_key), '--key-id', notary_key_id,
                            '--issuer', notary_issuer])
            raw = subprocess.check_output(cmd, text=True)
            status = json.loads(raw).get('status')
            release_format.require(status == 'Accepted', f'notarization failed: {status}')


def _upload_put(bundle_path, put_url):
    parsed = urllib.parse.urlsplit(put_url)
    release_format.require(parsed.scheme == 'https' and bool(parsed.hostname),
                           'upload PUT URL must use https')
    bundle_path = Path(bundle_path)
    size = bundle_path.stat().st_size
    with bundle_path.open('rb') as handle:
        req = urllib.request.Request(
            put_url,
            data=handle,
            method='PUT',
            headers={'Content-Type': 'application/gzip', 'Content-Length': str(size)},
        )
        with urllib.request.urlopen(req, timeout=300) as resp:
            release_format.require(200 <= resp.status < 300, f'upload failed with HTTP {resp.status}')


def _build_in_worktree(app, tag, worktree, stage_dir, args):
    env = os.environ.copy()
    release_py = str(worktree / 'scripts/release.py')
    subprocess.check_call(
        [sys.executable, '-B', release_py, 'plan', '--app', app, '--tag', tag, '--require-main'],
        cwd=worktree, env=env,
    )
    identity, team = (
        _resolve_signing_identity(args.identity, args.team)
        if args.sign and app != 'mobile'
        else (None, None)
    )

    if app in ('core', 'cli'):
        flags = subprocess.check_output(
            [sys.executable, '-B', str(worktree / 'scripts/release-rustflags.py')],
            cwd=worktree, text=True, env=env,
        ).strip()
        env['CARGO_ENCODED_RUSTFLAGS'] = flags
        pkg = 'vibeface-core' if app == 'core' else 'vibeface'
        subprocess.check_call(
            ['cargo', 'build', '--release', '--locked', '-p', pkg, '--target', MACOS_TARGET],
            cwd=worktree, env=env,
        )
        binary = worktree / 'target' / MACOS_TARGET / 'release' / pkg
        if identity:
            _sign_and_notarize_binary(
                binary, identity,
                notary_profile=args.notary_profile,
                notary_key=args.notary_key,
                notary_key_id=args.notary_key_id,
                notary_issuer=args.notary_issuer,
            )
        if app == 'core':
            subprocess.check_call(
                [sys.executable, '-B', release_py, 'component', 'core',
                 '--input', str(binary), '--target', MACOS_TARGET, '--output', str(stage_dir)],
                cwd=worktree, env=env,
            )
            # Keep only the archive and its checksum; CI regenerates release.json after verification.
            (stage_dir / 'release.json').unlink(missing_ok=True)
            return

        with tempfile.TemporaryDirectory(prefix='vibeface-cli-local-') as tmp:
            tmp_path = Path(tmp)
            native_dir = tmp_path / 'native'
            core_dir = tmp_path / 'core'
            app_dir = tmp_path / 'app'
            smoke_dir = tmp_path / 'smoke'
            subprocess.check_call(
                [sys.executable, '-B', release_py, 'stage-native', '--app', 'cli',
                 '--target', MACOS_TARGET, '--input', str(binary.parent),
                 '--output', str(native_dir)],
                cwd=worktree, env=env,
            )
            subprocess.check_call(
                [sys.executable, '-B', release_py, 'dependency', '--app', 'cli',
                 '--dependency', 'core', '--target', MACOS_TARGET, '--output', str(core_dir)],
                cwd=worktree, env=env,
            )
            subprocess.check_call(
                [sys.executable, '-B', release_py, 'dependency', '--app', 'cli',
                 '--dependency', 'app', '--target', MACOS_TARGET, '--output', str(app_dir)],
                cwd=worktree, env=env,
            )
            core_archive = next(core_dir.glob('*.tar.gz'))
            app_archive = next(app_dir.glob('*.tar.gz'))
            subprocess.check_call(
                [sys.executable, '-B', release_py, 'compose', '--target', MACOS_TARGET,
                 '--native-dir', str(native_dir), '--app-archive', str(app_archive),
                 '--core-archive', str(core_archive), '--output', str(stage_dir)],
                cwd=worktree, env=env,
            )
            composed = next(stage_dir.glob('vibeface-*.tar.gz'))
            smoke_dir.mkdir(parents=True)
            subprocess.check_call(['tar', '-xzf', str(composed), '-C', str(smoke_dir)])
            pkg_root = next(p for p in smoke_dir.iterdir() if p.is_dir())
            subprocess.check_call([str(pkg_root / 'vibeface'), '--help'], stdout=subprocess.DEVNULL)
            subprocess.check_call([str(pkg_root / 'vibeface-core'), '--version'], stdout=subprocess.DEVNULL)
            subprocess.check_call(
                [sys.executable, '-B', str(worktree / 'scripts/verify-node.py'),
                 '--binary', str(pkg_root / 'vibeface'),
                 '--core-binary', str(pkg_root / 'vibeface-core'),
                 '--crypto-module', str(pkg_root / 'web/vibeface_secure.js'),
                 '--artifacts', str(tmp_path / 'smoke-artifacts'),
                 '--web-only'],
                cwd=worktree, env=env,
            )
        # Keep only the archive and its checksum; CI regenerates release.json after verification.
        (stage_dir / 'release.json').unlink(missing_ok=True)
        return

    if app == 'desktop':
        with tempfile.TemporaryDirectory(prefix='vibeface-desktop-local-') as tmp:
            tmp_path = Path(tmp)
            runtime_dl = tmp_path / 'native-release'
            runtime_dir = tmp_path / 'runtime'
            subprocess.check_call(
                [sys.executable, '-B', release_py, 'dependency', '--app', 'desktop',
                 '--dependency', 'cli', '--target', MACOS_TARGET, '--output', str(runtime_dl)],
                cwd=worktree, env=env,
            )
            runtime_archive = next(runtime_dl.glob('vibeface-*.tar.gz'))
            runtime_dir.mkdir(parents=True)
            subprocess.check_call(['tar', '-xzf', str(runtime_archive), '-C', str(runtime_dir)])
            unpacked = next(p for p in runtime_dir.iterdir() if p.is_dir())
            cmd = [
                'node', str(worktree / 'scripts/build-desktop.mjs'),
                '--target', MACOS_TARGET,
                '--runtime-dir', str(unpacked),
                '--runtime-archive', str(runtime_archive),
                '--output', str(stage_dir),
            ]
            if identity:
                release_format.require(
                    not args.notary_profile,
                    'desktop --sign requires --notary-key/--notary-key-id/--notary-issuer instead of --notary-profile',
                )
                release_format.require(
                    bool(team),
                    'desktop --sign requires a 10-character Apple Team ID; pass --team',
                )
                cmd.append('--sign')
                env['VIBEFACE_CODESIGN_IDENTITY'] = identity
                env['VIBEFACE_CODESIGN_TEAM'] = team
                if args.notary_key:
                    env['VIBEFACE_NOTARY_KEY'] = str(args.notary_key)
                if args.notary_key_id:
                    env['VIBEFACE_NOTARY_KEY_ID'] = args.notary_key_id
                if args.notary_issuer:
                    env['VIBEFACE_NOTARY_ISSUER'] = args.notary_issuer
            subprocess.check_call(cmd, cwd=worktree, env=env)
            subprocess.check_call(
                ['node', str(worktree / 'scripts/verify-desktop.mjs'),
                 '--target', MACOS_TARGET, '--input', str(stage_dir)],
                cwd=worktree, env=env,
            )
            subprocess.check_call(
                [sys.executable, '-B', release_py, 'manifest', 'desktop', str(stage_dir)],
                cwd=worktree, env=env,
            )
        return

    if app == 'mobile':
        _, ver, _ = release_format.parse_tag(tag)
        source_sha = release_context.run('git', 'rev-parse', 'HEAD', cwd=worktree)
        subprocess.check_call(
            ['bash', str(worktree / 'scripts/build-ios.sh'), ver, source_sha],
            cwd=worktree, env=env,
        )
        xcarchive = worktree / '.artifacts/ios-build/Vibeface.xcarchive'
        signed = (worktree / '.artifacts/ios-build/export/Vibeface.ipa').is_file()
        archive_name = f'vibeface-{ver}-ios-device-{"signed" if signed else "unsigned"}.xcarchive.zip'
        archive_path = stage_dir / archive_name
        subprocess.check_call(
            ['ditto', '-c', '-k', '--sequesterRsrc', '--keepParent', str(xcarchive), str(archive_path)],
            cwd=worktree,
        )
        verify_cmd = [
            sys.executable, '-B', str(worktree / 'scripts/verify-ios-archive.py'),
            '--archive', str(xcarchive),
            '--zip', str(archive_path),
            '--source-sha', source_sha,
            '--release-version', ver,
            '--output', str(stage_dir / (archive_name + '.provenance.json')),
        ]
        if signed:
            verify_cmd.append('--signed')
        subprocess.check_call(verify_cmd, cwd=worktree, env=env)
        if signed:
            ipa_name = f'vibeface-{ver}-ios.ipa'
            ipa_path = stage_dir / ipa_name
            shutil.copy2(worktree / '.artifacts/ios-build/export/Vibeface.ipa', ipa_path)
            subprocess.check_call(
                [sys.executable, '-B', str(worktree / 'scripts/verify-ios-ipa.py'),
                 '--ipa', str(ipa_path),
                 '--source-sha', source_sha,
                 '--release-version', ver,
                 '--output', str(stage_dir / (ipa_name + '.provenance.json'))],
                cwd=worktree, env=env,
            )
        subprocess.check_call(
            [sys.executable, '-B', release_py, 'manifest', 'mobile', str(stage_dir)],
            cwd=worktree, env=env,
        )
        return


def self_test():
    ver = '0.0.1-hourly.20261227090000'
    tag = f'cli-v{ver}'
    assert resolve_workflow('core') == 'release-core.yml'
    assert resolve_workflow('cli') == 'release.yml'
    assert resolve_workflow('desktop') == 'release-desktop-app.yml'
    assert resolve_workflow('mobile') == 'release-mobile.yml'
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp) / 'stage'
        stage.mkdir()
        (stage / 'a.txt').write_text('alpha\n')
        (stage / 'b.txt').write_text('beta\n')
        bundle = Path(tmp) / 'bundle.tar.gz'
        sha = pack_flat_bundle(stage, bundle)
        assert re.fullmatch(r'[0-9a-f]{64}', sha)
        assert bundle.with_name(bundle.name + '.sha256').read_text() == f'{sha}  bundle.tar.gz\n'
        with tarfile.open(bundle, 'r:gz') as tar:
            names = [m.name for m in tar.getmembers()]
            assert names == ['a.txt', 'b.txt']
            assert all(m.uid == 0 and m.gid == 0 and m.uname == '' and m.gname == '' for m in tar.getmembers())
        cmd = build_dispatch_command('cli', tag, 'https://releases.example.com/bundle.tar.gz', sha, publish=True)
        assert cmd == [
            'gh', 'workflow', 'run', 'release.yml',
            '--ref', tag,
            '-f', f'tag={tag}',
            '-F', 'publish=true',
            '-f', 'macos_mode=local-upload',
            '-f', 'local_macos_url=https://releases.example.com/bundle.tar.gz',
            '-f', f'local_macos_sha256={sha}',
        ]
        try:
            build_dispatch_command('cli', tag, 'http://releases.example.com/bundle.tar.gz', sha)
        except ValueError:
            pass
        else:
            raise AssertionError('non-HTTPS public URL accepted')
    print('release-macos-local self-test passed: workflow mapping, deterministic bundle, dispatch command')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--self-test', action='store_true')
    parser.add_argument('--app', choices=('core', 'cli', 'desktop', 'mobile'))
    parser.add_argument('--tag')
    parser.add_argument('--sign', action='store_true')
    parser.add_argument('--identity')
    parser.add_argument('--team')
    parser.add_argument('--notary-profile')
    parser.add_argument('--notary-key', type=Path)
    parser.add_argument('--notary-key-id')
    parser.add_argument('--notary-issuer')
    parser.add_argument('--output', type=Path)
    parser.add_argument('--upload-put-url')
    parser.add_argument('--public-url')
    parser.add_argument('--dispatch', action='store_true')
    parser.add_argument('--publish', action='store_true')
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return
    release_format.require(args.app and args.tag, '--app and --tag are required')
    parsed_app, ver, _ = release_format.parse_tag(args.tag)
    release_format.require(parsed_app == args.app, 'tag does not match --app')
    release_format.require(sys.platform == 'darwin' and platform.machine() == 'arm64',
                           'local macOS release builds require Apple Silicon macOS')
    if args.dispatch:
        release_format.require(bool(args.public_url), '--dispatch requires --public-url')
    out_dir = args.output or (release_context.ROOT / '.artifacts/local-macos' / args.tag)
    out_dir.mkdir(parents=True, exist_ok=True)
    stage_dir = out_dir / 'stage'
    shutil.rmtree(stage_dir, ignore_errors=True)
    stage_dir.mkdir(parents=True)
    worktree = out_dir / 'worktree'
    commit = release_context.run('git', 'rev-parse', f'{args.tag}^{{commit}}')
    subprocess.check_call(
        ['git', 'worktree', 'add', '--detach', str(worktree), commit],
        cwd=release_context.ROOT,
    )
    try:
        _build_in_worktree(args.app, args.tag, worktree, stage_dir, args)
    finally:
        subprocess.run(
            ['git', 'worktree', 'remove', '--force', str(worktree)],
            cwd=release_context.ROOT,
            check=False,
        )
    bundle = out_dir / f'local-macos-{args.app}-{ver}.tar.gz'
    sha = pack_flat_bundle(stage_dir, bundle)
    if args.upload_put_url:
        _upload_put(bundle, args.upload_put_url)
    summary = {
        'app': args.app,
        'tag': args.tag,
        'bundle': str(bundle),
        'sha256': sha,
        'workflow': resolve_workflow(args.app),
    }
    if args.public_url:
        cmd = build_dispatch_command(args.app, args.tag, args.public_url, sha, publish=args.publish)
        summary['dispatch_command'] = cmd
        if args.dispatch:
            subprocess.check_call(cmd)
    print(json.dumps(summary, indent=2))


if __name__ == '__main__':
    main()
