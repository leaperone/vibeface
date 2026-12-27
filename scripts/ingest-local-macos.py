#!/usr/bin/env python3
"""Download and strictly verify a locally built macOS release bundle on CI."""
import argparse
import gzip
import hashlib
import ipaddress
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import socket
import sys
import tarfile
import tempfile
import urllib.error
import urllib.parse
import urllib.request

sys.dont_write_bytecode = True
import release_archive
import release_context
import release_format
import release_inventory

MACOS_TARGET = 'aarch64-apple-darwin'
MAX_REDIRECTS = 5
MAX_BUNDLE_BYTES = {
    'core': 512 * 1024 * 1024,
    'cli': 512 * 1024 * 1024,
    'desktop': 512 * 1024 * 1024,
    'mobile': 1536 * 1024 * 1024,
}
SAFE_FLAT_FILE = re.compile(r'^[a-zA-Z0-9._-]+$')


def _is_global_ip(text):
    addr = ipaddress.ip_address(text)
    if addr.version == 6 and addr.ipv4_mapped is not None:
        addr = addr.ipv4_mapped
    return addr.is_global


def validate_public_https_url(url, resolver=socket.getaddrinfo):
    """Require an HTTPS URL with no userinfo whose resolved IPs are all globally routable."""
    release_format.require(isinstance(url, str) and url.strip() == url and len(url) <= 4096,
                           'invalid bundle URL')
    parsed = urllib.parse.urlsplit(url)
    release_format.require(parsed.scheme == 'https', 'bundle URL must use https')
    release_format.require(parsed.username is None and parsed.password is None,
                           'bundle URL must not contain credentials')
    release_format.require(not parsed.fragment, 'bundle URL must not contain a fragment')
    host = parsed.hostname
    release_format.require(bool(host), 'bundle URL requires a host')
    port = parsed.port or 443
    try:
        ip_literal = ipaddress.ip_address(host)
    except ValueError:
        ip_literal = None
    if ip_literal is not None:
        release_format.require(_is_global_ip(str(ip_literal)),
                               'bundle URL must not point to a non-global IP address')
        return parsed
    infos = resolver(host, port, type=socket.SOCK_STREAM)
    release_format.require(bool(infos), 'bundle URL host did not resolve')
    for info in infos:
        ip_text = info[4][0]
        release_format.require(_is_global_ip(ip_text),
                               f'bundle URL resolves to a non-global IP address: {ip_text}')
    return parsed


class _SafeRedirectHandler(urllib.request.HTTPRedirectHandler):
    def __init__(self, resolver=socket.getaddrinfo):
        super().__init__()
        self._resolver = resolver
        self._hops = 0

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        self._hops += 1
        release_format.require(self._hops <= MAX_REDIRECTS, 'too many redirects downloading bundle')
        resolved = urllib.parse.urljoin(req.full_url, newurl)
        validate_public_https_url(resolved, resolver=self._resolver)
        return super().redirect_request(req, fp, code, msg, headers, resolved)


def download_verified_bundle(url, expected_sha256, destination, max_bytes,
                             opener=None, resolver=socket.getaddrinfo):
    """Stream download over validated HTTPS and reject digest mismatch before opening tar."""
    release_format.require(isinstance(expected_sha256, str)
                           and re.fullmatch(r'[0-9a-fA-F]{64}', expected_sha256),
                           'expected SHA-256 must be 64 hex characters')
    expected = expected_sha256.lower()
    validate_public_https_url(url, resolver=resolver)
    if opener is None:
        opener = urllib.request.build_opener(
            urllib.request.ProxyHandler({}),
            _SafeRedirectHandler(resolver=resolver),
        )
    request = urllib.request.Request(url, method='GET', headers={'User-Agent': 'vibeface-release-ingest/1'})
    hasher = hashlib.sha256()
    total = 0
    with opener.open(request, timeout=120) as response, destination.open('wb') as out:
        while True:
            chunk = response.read(1024 * 1024)
            if not chunk:
                break
            total += len(chunk)
            release_format.require(total <= max_bytes, 'downloaded bundle exceeds size limit')
            hasher.update(chunk)
            out.write(chunk)
    actual = hasher.hexdigest()
    if actual != expected:
        destination.unlink(missing_ok=True)
        raise ValueError(f'bundle SHA-256 mismatch: expected {expected}, got {actual}')
    return total


def extract_flat_bundle(archive_path, destination, max_unpacked=2 * 1024 * 1024 * 1024):
    """Extract only flat, safe regular files from a gzipped tar archive."""
    destination = Path(destination)
    destination.mkdir(parents=True, exist_ok=True)
    release_format.require(not any(destination.iterdir()), 'ingest output directory must be empty')
    seen = set()
    total_size = 0
    with tarfile.open(archive_path, mode='r:gz') as archive:
        members = archive.getmembers()
        release_format.require(0 < len(members) <= 64, 'unexpected bundle entry count')
        for member in members:
            release_format.require(member.isfile(), 'bundle must contain only regular files')
            name = member.name
            release_format.require(not name.startswith('/') and '\\' not in name,
                                   'unsafe bundle member path')
            parts = PurePosixPath(name).parts
            release_format.require(len(parts) == 1 and parts[0] not in ('', '.', '..')
                                   and SAFE_FLAT_FILE.fullmatch(parts[0]),
                                   f'bundle must contain only flat safe filenames: {name}')
            filename = parts[0]
            release_format.require(name == filename,
                                   f'bundle member path must be normalized: {name}')
            release_format.require(filename not in seen, f'duplicate bundle entry: {filename}')
            seen.add(filename)
            total_size += member.size
            release_format.require(total_size <= max_unpacked, 'unpacked bundle exceeds size limit')
        for member in members:
            filename = PurePosixPath(member.name).parts[0]
            src = archive.extractfile(member)
            release_format.require(src is not None, f'cannot read bundle member: {member.name}')
            target = destination / filename
            with src, target.open('wb') as dst:
                shutil.copyfileobj(src, dst)
            os.chmod(target, 0o644)
    return sorted(seen)


def verify_staged_app(app, output, source_sha, version=None, runtime_tag=None, root=None):
    """Verify unpacked local macOS artifacts match the repository identity and provenance."""
    output = Path(output)
    release_format.require(re.fullmatch(release_format.COMMIT, source_sha), 'invalid source SHA')
    root = Path(root) if root is not None else release_context.ROOT
    expected = release_context.identity(app, root=root)
    release_format.require(expected['source_commit'] == source_sha,
                           'checkout source commit does not match --source-sha')
    if version is not None:
        release_format.require(expected['version'] == version,
                               'checkout version does not match --version')
    files_present = {p.name for p in output.iterdir() if p.is_file()}
    release_format.require(all(not p.is_symlink() for p in output.iterdir()),
                           'symlinks are not allowed in ingested output')
    ver = expected['version']
    pins = {key: expected[key] for key in ('version', 'tag', 'source_commit', 'channel')}

    if app == 'core':
        archive_name = f'vibeface-core-{ver}-{MACOS_TARGET}.tar.gz'
        expected_names = {archive_name, archive_name + '.sha256'}
        release_format.require(files_present == expected_names,
                               f'unexpected core bundle files: {sorted(files_present)}')
        release_archive.verify_checksum_file(output, archive_name)
        with tempfile.TemporaryDirectory() as tmp:
            unpacked = release_archive.unpack(output / archive_name, Path(tmp) / 'unpack')
            info = release_archive.verify_component(
                unpacked, 'core', {**pins, 'target': MACOS_TARGET})
        release_inventory.manifest('core', output)
        return info

    if app == 'cli':
        archive_name = f'vibeface-{ver}-{MACOS_TARGET}.tar.gz'
        expected_names = {archive_name, archive_name + '.sha256'}
        release_format.require(files_present == expected_names,
                               f'unexpected cli bundle files: {sorted(files_present)}')
        release_archive.verify_checksum_file(output, archive_name)
        deps = release_context.dependencies('cli', root=root, required=True)
        expected_manifest = {
            **expected,
            'dependencies': deps,
        }
        with tempfile.TemporaryDirectory() as tmp:
            unpacked = release_archive.unpack(output / archive_name, Path(tmp) / 'unpack')
            build = release_archive.verify_bundle(unpacked, MACOS_TARGET, expected_manifest)
        return build

    if app == 'desktop':
        if runtime_tag is not None:
            deps = release_context.dependencies('desktop', root=root, required=True)
            release_format.require(deps['cli']['tag'] == runtime_tag,
                                   'runtime tag does not match releases/desktop.json')
        expected_names = release_format.desktop_asset_names(ver, MACOS_TARGET)
        release_format.require(files_present - {'release.json'} == expected_names,
                               f'unexpected desktop bundle files: {sorted(files_present)}')
        info = release_archive.verify_desktop_receipt(output, MACOS_TARGET, pins)
        release_inventory.manifest('desktop', output)
        return info

    if app == 'mobile':
        signed = f'vibeface-{ver}-ios.ipa' in files_present
        expected_names = release_format.ios_asset_names(ver, signed=signed)
        release_format.require(files_present - {'release.json'} == expected_names,
                               f'unexpected mobile iOS bundle files: {sorted(files_present)}')
        release_archive.verify_ios_assets(output, pins)
        release_inventory.manifest('mobile', output)
        return {'app': 'mobile', 'version': ver, 'signed': signed}

    raise ValueError(f'unsupported app: {app}')


def ingest(app, url, expected_sha256, source_sha, output, version=None, runtime_tag=None,
           opener=None, resolver=socket.getaddrinfo, root=None):
    release_format.require(app in MAX_BUNDLE_BYTES, f'unsupported app: {app}')
    output = Path(output)
    output.mkdir(parents=True, exist_ok=True)
    release_format.require(not any(output.iterdir()), 'output directory must be empty')
    with tempfile.TemporaryDirectory(prefix='vibeface-ingest-') as tmp:
        bundle = Path(tmp) / 'bundle.tar.gz'
        download_verified_bundle(
            url, expected_sha256, bundle, MAX_BUNDLE_BYTES[app],
            opener=opener, resolver=resolver,
        )
        extract_flat_bundle(bundle, output)
    try:
        return verify_staged_app(app, output, source_sha, version=version,
                                 runtime_tag=runtime_tag, root=root)
    except Exception:
        shutil.rmtree(output, ignore_errors=True)
        raise


def _fake_resolver(host, port, type=0):
    mapping = {
        'releases.example.com': '93.184.216.34',
        'loopback.example.com': '127.0.0.1',
        'private.example.com': '10.0.0.5',
        'metadata.example.com': '169.254.169.254',
        'v6loop.example.com': '::1',
    }
    ip = mapping.get(host, '93.184.216.34')
    family = socket.AF_INET6 if ':' in ip else socket.AF_INET
    return [(family, socket.SOCK_STREAM, 6, '', (ip, port))]


class _MemoryResponse:
    def __init__(self, data):
        self._data = data
        self._offset = 0

    def read(self, n=-1):
        if n < 0:
            chunk = self._data[self._offset:]
            self._offset = len(self._data)
            return chunk
        chunk = self._data[self._offset:self._offset + n]
        self._offset += len(chunk)
        return chunk

    def __enter__(self):
        return self

    def __exit__(self, *args):
        return False


class _MemoryOpener:
    def __init__(self, data):
        self._data = data

    def open(self, request, timeout=0):
        return _MemoryResponse(self._data)


def _make_flat_tgz(path, files):
    with path.open('wb') as raw:
        with gzip.GzipFile(filename='', fileobj=raw, mode='wb', mtime=0) as gz:
            with tarfile.open(fileobj=gz, mode='w') as tar:
                for name, data in sorted(files.items()):
                    info = tarfile.TarInfo(name=name)
                    info.size = len(data)
                    info.mode = 0o644
                    info.uid = info.gid = 0
                    info.uname = info.gname = ''
                    tar.addfile(info, __import__('io').BytesIO(data))
    return release_archive.digest(path)


def self_test():
    # 1. URL validation rejects non-HTTPS, credentials, and non-global IPs.
    validate_public_https_url('https://releases.example.com/bundle.tar.gz', resolver=_fake_resolver)
    for bad_url in (
        'http://releases.example.com/bundle.tar.gz',
        'https://user:pass@releases.example.com/bundle.tar.gz',
        'https://releases.example.com/bundle.tar.gz#frag',
        'https://127.0.0.1/bundle.tar.gz',
        'https://10.0.0.5/bundle.tar.gz',
        'https://169.254.169.254/latest/meta-data',
        'https://loopback.example.com/bundle.tar.gz',
        'https://private.example.com/bundle.tar.gz',
        'https://metadata.example.com/bundle.tar.gz',
        'https://v6loop.example.com/bundle.tar.gz',
        'https://[::ffff:127.0.0.1]/bundle.tar.gz',
    ):
        try:
            validate_public_https_url(bad_url, resolver=_fake_resolver)
        except ValueError:
            pass
        else:
            raise AssertionError(f'unsafe URL accepted: {bad_url}')

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        # 2. Digest mismatch fails before unpacking.
        bundle = root / 'bad.tar.gz'
        real_sha = _make_flat_tgz(bundle, {'hello.txt': b'hi'})
        try:
            download_verified_bundle(
                'https://releases.example.com/bad.tar.gz',
                '0' * 64,
                root / 'dl.tar.gz',
                1024 * 1024,
                opener=_MemoryOpener(bundle.read_bytes()),
                resolver=_fake_resolver,
            )
        except ValueError as err:
            assert 'SHA-256 mismatch' in str(err)
            assert not (root / 'dl.tar.gz').exists()
        else:
            raise AssertionError('SHA-256 mismatch was accepted')

        # 3. Tar symlink and traversal entries are rejected.
        sym_tgz = root / 'sym.tar.gz'
        with tarfile.open(sym_tgz, 'w:gz') as tar:
            info = tarfile.TarInfo('link')
            info.type = tarfile.SYMTYPE
            info.linkname = '/etc/passwd'
            tar.addfile(info)
        try:
            extract_flat_bundle(sym_tgz, root / 'out-sym')
        except ValueError:
            pass
        else:
            raise AssertionError('symlink tar entry was accepted')

        trav_tgz = root / 'trav.tar.gz'
        with tarfile.open(trav_tgz, 'w:gz') as tar:
            info = tarfile.TarInfo('../escape.txt')
            data = b'nope'
            info.size = len(data)
            tar.addfile(info, __import__('io').BytesIO(data))
        try:
            extract_flat_bundle(trav_tgz, root / 'out-trav')
        except ValueError:
            pass
        else:
            raise AssertionError('path traversal tar entry was accepted')

        dotslash_tgz = root / 'dotslash.tar.gz'
        with tarfile.open(dotslash_tgz, 'w:gz') as tar:
            info = tarfile.TarInfo('./file.txt')
            data = b'nope'
            info.size = len(data)
            tar.addfile(info, __import__('io').BytesIO(data))
        try:
            extract_flat_bundle(dotslash_tgz, root / 'out-dotslash')
        except ValueError:
            pass
        else:
            raise AssertionError('unnormalized ./ tar entry was accepted')

        # 4. Valid core and cli fixtures pass ingestion & provenance checks.
        real_core = release_context.identity('core')
        ver = real_core['version']
        commit = real_core['source_commit']
        core_stage = root / 'core-stage'
        core_dir = core_stage / f'vibeface-core-{ver}-{MACOS_TARGET}'
        core_dir.mkdir(parents=True)
        (core_dir / 'vibeface-core').write_bytes(b'core-fixture')
        os.chmod(core_dir / 'vibeface-core', 0o755)
        comp = {
            **real_core,
            'schema': release_format.SCHEMA_VERSION,
            'target': MACOS_TARGET,
            'data_epoch': release_context.control_constant('DATA_EPOCH'),
            'files': release_archive.files(core_dir),
        }
        release_archive.write_json(core_dir / 'COMPONENT-INFO.json', comp)
        core_archive = core_stage / f'vibeface-core-{ver}-{MACOS_TARGET}.tar.gz'
        release_archive.public_archive(core_dir, core_archive)
        core_bundle = root / 'core-bundle.tar.gz'
        core_sha = _make_flat_tgz(core_bundle, {
            core_archive.name: core_archive.read_bytes(),
            core_archive.name + '.sha256': core_archive.with_name(core_archive.name + '.sha256').read_bytes(),
        })
        core_out = root / 'ingested-core'
        result = ingest(
            'core',
            'https://releases.example.com/core-bundle.tar.gz',
            core_sha,
            commit,
            core_out,
            version=ver,
            opener=_MemoryOpener(core_bundle.read_bytes()),
            resolver=_fake_resolver,
        )
        assert result['app'] == 'core' and result['target'] == MACOS_TARGET
        assert (core_out / 'release.json').is_file()

        # CLI fixture with synthetic checkout root and releases/cli.json pins.
        fake_repo = root / 'fake-repo'
        (fake_repo / 'apps/cli').mkdir(parents=True)
        (fake_repo / 'releases').mkdir(parents=True)
        (fake_repo / 'apps/cli/Cargo.toml').write_text(f'[package]\nname = "vibeface"\nversion = "{ver}"\n')
        fake_core_sha = 'b' * 40
        fake_app_sha = 'c' * 40
        pins = {
            'core': {
                'tag': f'core-v{ver}',
                'version': ver,
                'source_commit': fake_core_sha,
                'manifest_sha256': '1' * 64,
            },
            'app': {
                'tag': f'app-v{ver}',
                'version': ver,
                'source_commit': fake_app_sha,
                'manifest_sha256': '2' * 64,
            },
        }
        release_archive.write_json(fake_repo / 'releases/cli.json', pins)
        # Initialize minimal git repo so release_context.identity reads HEAD.
        import subprocess
        subprocess.check_call(['git', 'init', '-q'], cwd=fake_repo)
        subprocess.check_call(['git', 'config', 'user.email', 'ci@example.com'], cwd=fake_repo)
        subprocess.check_call(['git', 'config', 'user.name', 'CI'], cwd=fake_repo)
        subprocess.check_call(['git', 'add', '-A'], cwd=fake_repo)
        subprocess.check_call(['git', 'commit', '-q', '-m', 'init'], cwd=fake_repo)
        fake_head = release_context.run('git', 'rev-parse', 'HEAD', cwd=fake_repo)
        cli_stage = root / 'cli-stage'
        cli_dir = cli_stage / f'vibeface-{ver}-{MACOS_TARGET}'
        cli_dir.mkdir(parents=True)
        (cli_dir / 'vibeface').write_bytes(b'cli-fixture')
        (cli_dir / 'vibeface-core').write_bytes(b'core-fixture')
        os.chmod(cli_dir / 'vibeface', 0o755)
        os.chmod(cli_dir / 'vibeface-core', 0o755)
        contracts = release_context.contracts()
        build = {
            'version': ver,
            'target': MACOS_TARGET,
            'source_commit': fake_head,
            **contracts,
            'core_version': ver,
            'core_source_commit': fake_core_sha,
            'app_version': ver,
            'app_source_commit': fake_app_sha,
        }
        release_archive.write_json(cli_dir / 'BUILD-INFO.json', build)
        (cli_dir / 'FILES.sha256').write_text(
            ''.join(f'{h}  {n}\n' for n, h in release_archive.files(cli_dir, ('FILES.sha256',)).items()),
            encoding='utf-8',
            newline='\n',
        )
        cli_archive = cli_stage / f'vibeface-{ver}-{MACOS_TARGET}.tar.gz'
        release_archive.public_archive(cli_dir, cli_archive)
        cli_bundle = root / 'cli-bundle.tar.gz'
        cli_sha = _make_flat_tgz(cli_bundle, {
            cli_archive.name: cli_archive.read_bytes(),
            cli_archive.name + '.sha256': cli_archive.with_name(cli_archive.name + '.sha256').read_bytes(),
        })
        cli_out = root / 'ingested-cli'
        cli_result = ingest(
            'cli',
            'https://releases.example.com/cli-bundle.tar.gz',
            cli_sha,
            fake_head,
            cli_out,
            version=ver,
            opener=_MemoryOpener(cli_bundle.read_bytes()),
            resolver=_fake_resolver,
            root=fake_repo,
        )
        assert cli_result['target'] == MACOS_TARGET and cli_result['source_commit'] == fake_head
        assert real_sha

    print('ingest-local-macos self-test passed: HTTPS/IP guards, SHA-256 gate, tar safety, core/cli provenance')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--self-test', action='store_true')
    parser.add_argument('--app', choices=('core', 'cli', 'desktop', 'mobile'))
    parser.add_argument('--url')
    parser.add_argument('--sha256')
    parser.add_argument('--source-sha')
    parser.add_argument('--version')
    parser.add_argument('--runtime-tag')
    parser.add_argument('--output', type=Path)
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return
    for name in ('app', 'url', 'sha256', 'source_sha', 'output'):
        release_format.require(getattr(args, name) is not None, f'--{name.replace("_", "-")} is required')
    result = ingest(
        args.app, args.url, args.sha256, args.source_sha, args.output,
        version=args.version, runtime_tag=args.runtime_tag,
    )
    print(json.dumps(result))


if __name__ == '__main__':
    main()
