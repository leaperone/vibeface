#!/usr/bin/env python3
"""Activate an already imported official service image without building or initializing data."""
import argparse
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import select
import shutil
import stat
import subprocess
import sys
import tarfile
import time
import uuid
from unittest import TestCase


CORE_ROLES = ('node',)
ROLES = (*CORE_ROLES, 'app', 'www')
IMAGE = r'sha256:[0-9a-f]{64}'
IMAGE_MANIFEST_TYPES = ('application/vnd.oci.image.manifest.v1+json',
                        'application/vnd.docker.distribution.manifest.v2+json')
ARCHIVE_METADATA_LIMIT = 4 * 1024 * 1024
VERSION = r'(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-rc\.[1-9][0-9]*|-hourly\.[0-9]{14})?'
DEPLOYED_VERSION = r'(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-rc\.[1-9][0-9]*|-hourly\.(?:[0-9]{14}|[0-9]{10}))?'
DOCKER = ['docker', '--host', 'unix:///var/run/docker.sock']
HEADER_NAMES = {'content-security-policy', 'x-content-type-options', 'x-frame-options',
                'referrer-policy', 'cache-control', 'x-vibeface-source', 'x-vibeface-version'}
STATIC_REGEX = r'\.(?:js|wasm|css|woff2?|svg|png|ico|json|webmanifest)$'
# Mounted one by one over the Node's own copies, so a certificate client must rewrite them in place.
TLS_FILES = ('tls-cert.pem', 'tls-key.pem')
UNIT_DIRS = ('/etc/systemd/system', '/run/systemd/system', '/usr/local/lib/systemd/system',
             '/usr/lib/systemd/system', '/lib/systemd/system')


@contextmanager
def activation_timing(phase):
    start = time.monotonic()
    outcome = 'error'
    try:
        yield
        outcome = 'success'
    finally:
        elapsed = time.monotonic() - start
        try:
            line = f'deploy-phase phase={phase} outcome={outcome} seconds={elapsed:.3f}\n'
            os.write(sys.stderr.fileno(), line.encode('ascii'))
        except (OSError, ValueError):
            pass


def require(condition, message):
    if not condition:
        raise ValueError(message)


def canonical_path(value):
    require(isinstance(value, str) and value.startswith('/') and str(Path(value)) == value
            and not any(part in ('.', '..') or 'trash' in part.lower() for part in Path(value).parts)
            and not any(c in value for c in '\r\n\x00,'), 'invalid absolute deployment path')
    return Path(value)


def validate_config(config):
    common = {'project', 'role', 'deploy_dir', 'listen'}
    require(isinstance(config, dict) and config.get('role') in ROLES, 'invalid service role')
    core = config['role'] in CORE_ROLES
    required = common | ({'data_dir', 'tls_dir', 'device_id', 'uid', 'gid'} if core else {'nginx_config', 'server_name'})
    require(required <= config.keys() and config.keys() <= required | {'public_url'},
            'unsupported or missing deployment configuration fields')
    require(re.fullmatch(r'[a-z][a-z0-9-]{0,47}', config['project']), 'invalid Compose project')
    # Browsers and devices reach the official node directly; a static container only its own host's nginx.
    host = '0.0.0.0' if config['role'] in CORE_ROLES else '127.0.0.1'
    require(re.fullmatch(re.escape(host) + r':[1-9][0-9]{0,4}', config['listen'])
            and int(config['listen'].split(':')[1]) <= 65535, 'listen must be an explicit port on ' + host)
    for name in ('deploy_dir', 'data_dir', 'tls_dir', 'nginx_config'):
        if name in config:
            canonical_path(config[name])
    if config['role'] in CORE_ROLES:
        require(re.fullmatch(r'[0-9a-f]{64}', config['device_id'])
                and all(type(config[n]) is int and 0 < config[n] <= 2**31 - 1 for n in ('uid', 'gid')),
                'invalid existing service identity')
        paths = [Path(config[name]) for name in ('data_dir', 'deploy_dir', 'tls_dir')]
        require(all(a != b and a not in b.parents for a in paths for b in paths if a is not b),
                'deployment files, Node data and TLS files must be separate')
    if 'nginx_config' in config:
        require(re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9.-]{0,252}', config['server_name']), 'invalid nginx server name')
    if 'public_url' in config:
        require(re.fullmatch(r'https://[a-zA-Z0-9][a-zA-Z0-9.:-]*(?::[0-9]+)?', config['public_url']),
                'public_url must be an HTTPS origin without credentials')
    return config


def checked_path(path, missing=False):
    for part in reversed((path, *path.parents)):
        try:
            metadata = part.lstat()
        except FileNotFoundError:
            require(missing and part == path, 'deployment path does not exist')
            continue
        require(not stat.S_ISLNK(metadata.st_mode), 'deployment paths must not traverse symbolic links')
    return path


def read_json(path):
    checked_path(path)
    require(path.is_file() and path.stat().st_size <= 1024 * 1024, 'invalid state file')
    return json.loads(path.read_text())


def atomic_write(path, data, metadata=None):
    checked_path(path, missing=True)
    temporary = path.with_name('.' + path.name + '.' + uuid.uuid4().hex)
    try:
        with temporary.open('xb') as output:
            os.fchmod(output.fileno(), stat.S_IMODE(metadata.st_mode) if metadata else 0o600)
            if metadata:
                os.fchown(output.fileno(), metadata.st_uid, metadata.st_gid)
            output.write(data)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, path)
        with open_directory(path.parent) as descriptor:
            os.fsync(descriptor)
    finally:
        temporary.unlink(missing_ok=True)


@contextmanager
def open_directory(path):
    descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        yield descriptor
    finally:
        os.close(descriptor)


def write_json(path, value):
    atomic_write(path, (json.dumps(value, sort_keys=True, indent=2) + '\n').encode())


def command(*args, timeout=120, check=True):
    result = subprocess.run(args, capture_output=True, text=True, timeout=timeout)
    require(len(result.stdout) <= 2 * 1024 * 1024, 'external command response is too large')
    if check:
        require(result.returncode == 0, 'external command failed: ' + Path(args[0]).name)
    return result


def docker(*args, **kwargs):
    return command(*DOCKER, *args, **kwargs).stdout.strip()


def archive_images(archive, image):
    """Prove a `docker save` archive holds only the pinned image; return the IDs a Docker store may load it as.

    The pinned ID is the image configuration digest from the build runner's classic store. A host on the
    containerd image store names the same image by its manifest digest, so that ID is accepted only after the
    manifest is read back from the archive, hashed, and found to reference the pinned configuration.
    """
    require(re.fullmatch(IMAGE, image), 'invalid pinned image ID')
    with tarfile.open(archive, 'r:gz') as bundle:
        def entry(name):
            try:
                member = bundle.getmember(name)
            except KeyError:
                raise ValueError('image archive entry is missing') from None
            require(member.isfile() and member.size <= ARCHIVE_METADATA_LIMIT, 'image archive entry is not a bounded file')
            return bundle.extractfile(member).read()

        def blob(digest):
            require(type(digest) is str and re.fullmatch(IMAGE, digest), 'invalid image archive blob digest')
            content = entry('blobs/sha256/' + digest.removeprefix('sha256:'))
            require('sha256:' + hashlib.sha256(content).hexdigest() == digest, 'image archive blob differs from its digest')
            return content

        saved = json.loads(entry('manifest.json'))
        require(type(saved) is list and len(saved) == 1 and type(saved[0]) is dict
                and saved[0].get('Config') == 'blobs/sha256/' + image.removeprefix('sha256:'),
                'image archive differs from the pinned image ID')
        blob(image)
        index = json.loads(entry('index.json'))
        manifests = index.get('manifests') if type(index) is dict else None
        require(type(manifests) is list and len(manifests) == 1 and type(manifests[0]) is dict
                and manifests[0].get('mediaType') in IMAGE_MANIFEST_TYPES, 'image archive must index exactly one image manifest')
        manifest = json.loads(blob(manifests[0].get('digest')))
        require(type(manifest) is dict and type(manifest.get('config')) is dict
                and manifest['config'].get('digest') == image, 'image archive manifest differs from the pinned image ID')
        return image, manifests[0]['digest']


def import_image(archive, digest, image):
    """Load the verified archive and return the ID this host's Docker store gives the pinned image."""
    require(re.fullmatch(r'[0-9a-f]{64}', digest), 'invalid image archive digest')
    archive = checked_path(canonical_path(archive))
    require(archive.is_file(), 'image archive is not a regular file')
    checksum = hashlib.sha256()
    with archive.open('rb') as source:
        while block := source.read(1024 * 1024):
            checksum.update(block)
    require(checksum.hexdigest() == digest, 'transferred image archive digest differs')
    accepted = archive_images(archive, image)
    result = docker('load', '--input', str(archive), timeout=300)
    match = re.fullmatch(r'Loaded image ID: (' + IMAGE + r')', result)
    require(match is not None, 'Docker did not return one immutable imported image ID')
    require(match[1] in accepted, 'imported image differs from the pinned image')
    return match[1]


def compose(manifest, *args):
    directory = Path(manifest['directory'])
    return docker('compose', '--project-name', manifest['project'], '--env-file', str(directory / 'image.env'),
                  '-f', str(directory / 'compose.yaml'), '-f', str(directory / 'runtime.json'), *args)


def containers(manifest):
    ids = compose(manifest, 'ps', '--all', '--quiet', 'service').split()
    require(all(re.fullmatch(r'[0-9a-f]{64}', value) for value in ids) and len(ids) <= 1,
            'unexpected Compose container set')
    return ids


def container_info(manifest):
    ids = containers(manifest)
    require(len(ids) == 1, 'deployment has no unique container')
    info = json.loads(docker('container', 'inspect', ids[0]))[0]
    labels = info['Config']['Labels']
    require(labels.get('com.docker.compose.project') == manifest['project']
            and labels.get('com.docker.compose.service') == 'service'
            and labels.get('dev.vibeface.deployment') == manifest['fingerprint'],
            'container ownership or deployment configuration differs')
    require(info['Image'] == manifest['image'], 'container image differs')
    return ids[0], info


class ContainerNotRunning(ValueError):
    def __init__(self, state):
        super().__init__('container is not running')
        status = state.get('Status')
        self.diagnostic = 'container_state'
        if status not in ('created', 'restarting', 'removing', 'paused', 'exited', 'dead'):
            return
        self.diagnostic += f'; state={status}'
        code = state.get('ExitCode')
        if status in ('restarting', 'exited', 'dead') and type(code) is int and 0 <= code <= 255:
            self.diagnostic += f', exit_code={code}'
        oom = state.get('OOMKilled')
        if type(oom) is bool:
            self.diagnostic += ', oom_killed=' + ('true' if oom else 'false')


def healthy(manifest):
    container, info = container_info(manifest)
    if info['State']['Status'] != 'running':
        raise ContainerNotRunning(info['State'])
    require(info['State'].get('Health', {}).get('Status') == 'healthy', 'container health check has not passed')
    result = json.loads(docker('exec', container, 'python3', '/opt/vibeface/runtime.py', 'health'))
    require(result['status'] == 'running' and result['version'] == manifest['version'], 'running version differs')
    if manifest['role'] in CORE_ROLES:
        require(result['device_id'] == manifest['device_id'], 'running identity differs')
    else:
        require(result['source_commit'] == manifest['source_sha'], 'static source differs')
    return container


def running(manifest):
    # Health reloads config.json, which a release may rewrite in its own format before activation;
    # the maintenance lease proves the running Core's identity instead.
    container, info = container_info(manifest)
    require(info['State']['Status'] == 'running', 'previous container is not running at the pinned image')
    return container


def wait_healthy(manifest):
    checks = {
        'deployment has no unique container': 'container_missing',
        'unexpected Compose container set': 'container_inventory',
        'container ownership or deployment configuration differs': 'container_ownership',
        'container image differs': 'container_image',
        'container health check has not passed': 'container_health',
        'running version differs': 'running_version',
        'running identity differs': 'running_identity',
        'static source differs': 'static_source',
    }
    reason = 'status_unavailable'
    for _ in range(45):
        try:
            return healthy(manifest)
        except (ValueError, KeyError) as error:
            # Error details can contain command output; publish only the diagnostic category.
            reason = (error.diagnostic if isinstance(error, ContainerNotRunning)
                      else checks.get(str(error), 'status_unavailable'))
            time.sleep(2)
    raise ValueError(f'new container did not become healthy (last check: {reason})')


def stopped(manifest):
    for container in containers(manifest):
        info = json.loads(docker('container', 'inspect', container))[0]['State']
        require(not info['Running'] and info['Pid'] == 0, 'previous process must not start while the new one is running')


def stop(manifest):
    if containers(manifest):
        container_info(manifest)
    compose(manifest, 'stop', '--timeout', '90', 'service')
    stopped(manifest)


def core_environment(config, version, source):
    return {'VIBEFACE_ROLE': config['role'], 'VIBEFACE_EXPECTED_DEVICE': config['device_id'],
            'VIBEFACE_EXPECTED_VERSION': version, 'VIBEFACE_EXPECTED_SOURCE': source,
            'VIBEFACE_LISTEN': config['listen']}


def compose_runtime(config, image, version, source, fingerprint):
    service = {'image': image, 'labels': {'dev.vibeface.deployment': fingerprint}, 'tmpfs': ['/tmp:rw,nosuid,noexec,size=64m,mode=1777']}
    if config['role'] in CORE_ROLES:
        service.update(network_mode='host', user=f'{config["uid"]}:{config["gid"]}',
                       environment=core_environment(config, version, source),
                       volumes=[{'type': 'bind', 'source': config['data_dir'], 'target': '/data',
                                 'bind': {'create_host_path': False}},
                                *({'type': 'bind', 'source': config['tls_dir'] + '/' + name, 'target': '/data/' + name,
                                   'read_only': True, 'bind': {'create_host_path': False}} for name in TLS_FILES)],
                       # Each relay or browser connection takes descriptors; containers often start
                       # with a soft limit of 1024.
                       ulimits={'nofile': {'soft': 65536, 'hard': 65536}})
    else:
        service.update(user='101:101', ports=[{'target': 8080, 'published': config['listen'].split(':')[1],
                                             'host_ip': '127.0.0.1', 'protocol': 'tcp'}])
    return {'services': {'service': service}}


def tls_directory(config, owner=0):
    """The root directory the host's certificate client writes, which the Node may read but not change."""
    tls = checked_path(Path(config['tls_dir']))
    metadata = tls.lstat()
    require(stat.S_ISDIR(metadata.st_mode) and metadata.st_uid == owner and metadata.st_gid == config['gid']
            and stat.S_IMODE(metadata.st_mode) == 0o750, 'TLS directory must be root:gid with mode 0750')
    for name, group, mode in (('tls-cert.pem', None, 0o644), ('tls-key.pem', config['gid'], 0o640)):
        metadata = checked_path(tls / name).lstat()
        require(stat.S_ISREG(metadata.st_mode) and metadata.st_uid == owner and stat.S_IMODE(metadata.st_mode) == mode
                and group in (None, metadata.st_gid), 'TLS certificate must be root 0644 and its key root:gid 0640')
    return tls


def image_preflight(config, image, tag, source, version):
    info = json.loads(docker('image', 'inspect', image))[0]
    require(info['Id'] == image and info['Os'] == 'linux' and info['Architecture'] == 'amd64', 'image identity or platform differs')
    component = json.loads(docker('run', '--rm', '--network', 'none', '--read-only', '--entrypoint', 'python3',
                                  image, '/opt/vibeface/runtime.py', 'info'))
    require(component['app'] == ('core' if config['role'] in CORE_ROLES else config['role'])
            and component['version'] == version and component['tag'] == tag and component['source_commit'] == source,
            'image component differs from the selected published release')
    if config['role'] in CORE_ROLES:
        data = checked_path(Path(config['data_dir']))
        metadata = data.stat()
        require(data.is_dir() and stat.S_IMODE(metadata.st_mode) == 0o700
                and metadata.st_uid == config['uid'] and metadata.st_gid == config['gid'],
                'existing data ownership or permissions differ')
        for name in ('identity.json', 'data-epoch.json', 'config.json', 'node.lock', 'tls-cert.pem', 'tls-key.pem'):
            checked_path(data / name)
            require((data / name).is_file(), 'initialized Node files are required')
        epoch = read_json(data / 'data-epoch.json')
        require(epoch == {'data_epoch': component['data_epoch']} and type(epoch['data_epoch']) is int,
                'data epoch differs; migration is not allowed')
        tls = tls_directory(config)
        options = ['--user', f'{config["uid"]}:{config["gid"]}', '--tmpfs', '/tmp:rw,nosuid,noexec,mode=1777',
                   '--mount', f'type=bind,src={data},dst=/data,readonly']
        for name in TLS_FILES:
            options.extend(('--mount', f'type=bind,src={tls / name},dst=/data/{name},readonly'))
        for key, value in core_environment(config, version, source).items():
            options.extend(('--env', key + '=' + value))
        docker('run', '--rm', '--network', 'none', '--read-only', *options, image, 'guard')
        if 'public_url' in config:
            require(read_json(data / 'config.json')['public_url'] == config['public_url'], 'existing public URL differs')
    return component


def nginx_nodes(text):
    tokens = []
    pattern = re.compile(r'''\s+|\#[^\n]*|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[{};]|[^\s{};\#'"]+''')
    position = 0
    for match in pattern.finditer(text):
        require(match.start() == position, 'unsupported nginx syntax')
        position = match.end()
        if not match[0].isspace() and not match[0].startswith('#'):
            tokens.append((match[0], match.start(), match.end()))
    require(position == len(text), 'unsupported nginx syntax')
    def parse(index, nested):
        result = []
        while index < len(tokens):
            if tokens[index][0] == '}':
                require(nested, 'unexpected nginx block end')
                return result, index + 1
            start = tokens[index][1]
            words = []
            while index < len(tokens) and tokens[index][0] not in ('{', '}', ';'):
                words.append(tokens[index][0]); index += 1
            require(words and index < len(tokens) and tokens[index][0] != '}', 'invalid nginx directive')
            if tokens[index][0] == '{':
                children, index = parse(index + 1, True)
            else:
                children = None; index += 1
            result.append({'words': words, 'children': children, 'start': start, 'end': tokens[index - 1][2]})
        require(not nested, 'unclosed nginx block')
        return result, index
    return parse(0, False)[0]


MCP_PROXY_SELECTORS = {
    ('=', '/mcp'),
    ('^~', '/oauth/'),
    ('=', '/.well-known/oauth-protected-resource'),
    ('=', '/.well-known/oauth-protected-resource/mcp'),
    ('=', '/.well-known/oauth-authorization-server'),
}
MCP_PROXY_UPSTREAM = 'https://node.vibeface.dev:4792'
MCP_PROXY_DIRECTIVES = {
    'proxy_pass', 'proxy_http_version', 'proxy_set_header', 'proxy_ssl_server_name',
    'proxy_ssl_name', 'proxy_ssl_verify', 'proxy_ssl_trusted_certificate',
    'proxy_ssl_verify_depth', 'proxy_ssl_protocols', 'proxy_buffering',
    'proxy_intercept_errors', 'proxy_cache', 'proxy_read_timeout',
    'proxy_connect_timeout', 'proxy_send_timeout', 'limit_req', 'limit_conn',
}


def transform_nginx(text, config):
    servers = [node for node in nginx_nodes(text) if node['words'] == ['server'] and node['children']]
    targets = [server for server in servers
               if any(n['words'][0] == 'server_name' and config['server_name'] in n['words'][1:] for n in server['children'])
               and any(n['words'][0] == 'listen' and 'ssl' in n['words'][1:] for n in server['children'])]
    require(len(targets) == 1, 'nginx config must contain one matching TLS server')
    def indent(start):
        return text[text.rfind('\n', 0, start) + 1:start]
    def location(selector, body, start):
        return 'location ' + selector + ' {\n' + indent(start) + '    ' + body + '\n' + indent(start) + '}'
    edits, catchall = [], []
    for node in targets[0]['children']:
        words = node['words']
        if words[0] != 'location':
            require(words[0] != 'include', 'target nginx server must not include unverified routes')
            if words[0] in ('root', 'index') or (words[0] == 'add_header' and len(words) >= 3 and words[1].lower() in HEADER_NAMES):
                edits.append((node['start'], node['end'], ''))
            continue
        selector = ' '.join(words[1:])
        is_catchall = words == ['location', '/']
        if is_catchall:
            catchall.append(node['start'])
        is_static = is_catchall or (len(words) == 3 and words[1] in ('=', '^~') and words[2] in (
            '/assets/', '/generated/', '/manifest.webmanifest', '/vibeface_secure_bg.wasm',
            '/vibeface_secure.js', '/_shell.html', '/index.html', '/icon.svg', '/sw.js')) \
            or len(words) == 3 and words[1] in ('~', '~*') and words[2] == STATIC_REGEX
        directives = {n['words'][0] for n in node['children'] or []}
        require('try_files' not in directives or is_static, 'unrecognized static nginx location')
        if is_static:
            require(directives <= {'try_files', 'types', 'default_type', 'add_header', 'expires', 'access_log',
                                   'root', 'index', 'proxy_pass', 'proxy_set_header', 'proxy_http_version',
                                   'proxy_intercept_errors', 'proxy_cache'}, 'unsupported static nginx directives')
            body = ('proxy_pass http://' + config['listen'] + ';\n'
                    '        proxy_http_version 1.1;\n        proxy_set_header Host $host;\n'
                    '        proxy_set_header Connection "";\n        proxy_intercept_errors off;\n        proxy_cache off;')
        else:
            selector_key = tuple(words[1:])
            if config.get('role') == 'www' and selector_key in MCP_PROXY_SELECTORS:
                children = node['children'] or []
                require(bool(children) and all(n['children'] is None and n['words'][0] in MCP_PROXY_DIRECTIVES for n in children),
                        'unsupported MCP proxy nginx directives')
                upstreams = [n['words'][1:] for n in children if n['words'][0] == 'proxy_pass']
                require(upstreams == [[MCP_PROXY_UPSTREAM]],
                        'MCP proxy location must forward only to ' + MCP_PROXY_UPSTREAM)
                continue
            # Browsers call the official node directly, so the page host answers no API or relay route.
            require(bool(node['children']) and all(n['words'] == ['return', '404'] for n in node['children']),
                    'unrecognized static nginx location; API and relay routes must only return 404')
            continue
        edits.append((node['start'], node['end'], location(selector, body, node['start'])))
    require(len(catchall) == 1, 'expected nginx routes are missing')
    for start, end, replacement in sorted(edits, reverse=True):
        text = text[:start] + replacement + text[end:]
    nginx_nodes(text)
    return text


@contextmanager
def lease(previous):
    if previous:
        container = running(previous)
        process = subprocess.Popen([*DOCKER, 'exec', '-i', container, 'python3', '/opt/vibeface/runtime.py', 'lease'],
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        try:
            require(select.select([process.stdout], [], [], 20)[0], 'maintenance lease response timed out')
            response = process.stdout.readline(4097)
            require(len(response) <= 4096 and json.loads(response) == {'status': 'ready'}, 'maintenance lease refused')
            yield
        finally:
            process.stdin.close()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.terminate()
                process.wait(timeout=5)
    else:
        yield None


def units_using(path, roots=UNIT_DIRS):
    """Unit files and drop-ins naming `path` or a path under it in any field, read as text for systemd 219."""
    pattern = re.compile(re.escape(path) + r'(?![\w.-])')
    found = set()
    for root in roots:
        for directory, _, names in os.walk(root):
            for name in names:
                unit = Path(directory) / name
                try:
                    if unit.is_file() and unit.stat().st_size <= 1024 * 1024 \
                            and pattern.search(unit.read_text(errors='replace')):
                        found.add(str(unit))
                except OSError:
                    continue
    return sorted(found)


@contextmanager
def node_lock(config):
    path = checked_path(Path(config['data_dir']) / 'node.lock')
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield
    finally:
        os.close(descriptor)


def backup_data(config, destination):
    data = Path(config['data_dir'])
    # The Node is down while this runs and a confirmed release deletes the copy, so favor speed.
    with tarfile.open(destination, 'x:gz', compresslevel=1, dereference=False) as archive:
        for root, directories, names in os.walk(data, followlinks=False):
            for name in [*directories, *names]:
                path = Path(root) / name
                mode = path.lstat().st_mode
                require(stat.S_ISDIR(mode) or stat.S_ISREG(mode), 'offline backup refuses links and special files')
            archive.add(root, arcname=str(Path(root).relative_to(data)) or '.', recursive=False)
            for name in sorted(names):
                archive.add(Path(root) / name, arcname=str((Path(root) / name).relative_to(data)), recursive=False)
    os.chmod(destination, 0o600)
    with destination.open('rb') as handle:
        os.fsync(handle.fileno())


def nginx_apply(config, data, metadata):
    path = Path(config['nginx_config'])
    atomic_write(path, data, metadata)
    command('nginx', '-t')
    command('systemctl', 'reload', 'nginx.service')


def restored_previous(previous):
    if not previous:
        return False
    try:
        _, info = container_info(previous)
    except (ValueError, KeyError, json.JSONDecodeError):
        return False
    if not info['State']['Running']:
        return False
    wait_healthy(previous)
    return True


def previous_stopped(previous):
    if not previous:
        return False
    try:
        _, info = container_info(previous)
    except (ValueError, KeyError, json.JSONDecodeError):
        return False
    return not info['State']['Running'] and info['State']['Pid'] == 0


def rollback(journal, journal_path):
    target, config = journal['target'], journal['config']
    phase = journal['phase']
    if phase == 'prepared':
        journal['phase'] = 'rolled_back'
        write_json(journal_path, journal)
        return
    previous = journal['previous']
    restored = restored_previous(previous)
    if phase != 'stopping_previous' and not restored and not previous_stopped(previous):
        stop(target)
    if phase == 'switching_nginx' and journal.get('nginx_backup'):
        path = checked_path(Path(config['nginx_config']))
        nginx_apply(config, Path(journal['nginx_backup']).read_bytes(), path.stat())
    if config['role'] in CORE_ROLES and not restored:
        with node_lock(config):
            require(hashlib.sha256((Path(config['data_dir']) / 'identity.json').read_bytes()).hexdigest()
                    == journal['identity_sha256'], 'identity changed; automatic rollback was refused')
            if 'schema_plan' in journal:
                offline_tables(config, journal['schema_plan'], undo=True)
    if previous and not restored:
        compose(previous, 'up', '-d', '--no-build', '--pull', 'never', 'service')
        wait_healthy(previous)
    current_path = journal_path.parent / 'current.json'
    if previous:
        write_json(current_path, previous)
    else:
        current_path.unlink(missing_ok=True)
    journal['phase'] = 'rolled_back'
    write_json(journal_path, journal)


def nginx_matches(config, manifest):
    if 'nginx_config' in config:
        nginx = checked_path(Path(config['nginx_config']))
        require(hashlib.sha256(nginx.read_bytes()).hexdigest() == manifest['nginx_sha256'],
                'active nginx configuration differs; reconcile before retrying')


def deployment_dir(config, *, create=False):
    directory = checked_path(Path(config['deploy_dir']), missing=True)
    if create:
        directory.mkdir(mode=0o700, exist_ok=True)
    if directory.exists():
        require(directory.is_dir() and directory.stat().st_uid == 0
                and stat.S_IMODE(directory.stat().st_mode) == 0o700,
                'deployment directory must be private and root owned')
    return directory


@contextmanager
def deployment_lock():
    require(os.geteuid() == 0 and sys.platform == 'linux', 'activation requires root on the target Linux host')
    descriptor = os.open('/run/lock/vibeface-deploy.lock', os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        require(os.fstat(descriptor).st_uid == 0, 'deployment lock owner differs')
        yield
    finally:
        os.close(descriptor)


def check_interrupted(config, journal_path):
    if checked_path(journal_path, missing=True).exists():
        pending = read_json(journal_path)
        require(isinstance(pending, dict) and type(pending.get('schema')) is int and pending['schema'] == 1,
                'unsupported activation journal')
        if pending['phase'] not in ('confirmed', 'rolled_back'):
            require(all(pending['config'][key] == config[key] for key in ('role', 'project', 'deploy_dir')),
                    'interrupted activation belongs to a different service')
            rollback(pending, journal_path)
            raise ValueError('interrupted activation was rolled back; rerun after checking the previous service')
        return pending
    return None


def deployed_current(directory, journal):
    path = checked_path(directory / 'current.json', missing=True)
    if path.exists():
        current = read_json(path)
        require(isinstance(current, dict) and current, 'invalid current deployment receipt')
        return current
    require(journal is None or (journal['phase'] == 'rolled_back' and journal['previous'] is None),
            'current deployment receipt is missing despite managed deployment history')
    return None


def node_origin(config, current):
    require(config['role'] == 'node', 'only Node has a rehearsal predecessor')
    if current is None:
        return {'mode': 'first_install'}
    require(type(current.get('schema')) is int and current['schema'] == 1
            and all(current[key] == config[key] for key in ('role', 'project', 'device_id')),
            'current Node receipt belongs to a different service')
    tag, version, source = (current[key] for key in ('tag', 'version', 'source_sha'))
    require(re.fullmatch(DEPLOYED_VERSION, version) and tag == 'core-v' + version
            and re.fullmatch(r'[0-9a-f]{40}', source), 'invalid current Node release identity')
    return {'mode': 'upgrade', 'tag': tag, 'source_sha': source}


def read_node_origin(config):
    require(config['role'] == 'node', 'only Node has a rehearsal predecessor')
    with deployment_lock():
        directory = deployment_dir(config)
        current = None
        if directory.exists():
            journal = check_interrupted(config, directory / 'activation.json')
            current = deployed_current(directory, journal)
        origin = node_origin(config, current)
        if current:
            running(current)
        else:
            require(not units_using(config['data_dir']), 'an unmanaged systemd service uses the Node data directory')
        return origin


def read_node_schema(config):
    """Return the live Node database definitions without writing to it."""
    require(config['role'] == 'node', 'only Node has a data schema')
    import sqlite3
    path = checked_path(Path(config['data_dir']) / 'node.sqlite3')
    require(path.is_file(), 'the Node database is missing')
    # A cleanly closed database has no -wal: read it immutable so SQLite creates nothing beside it. A running
    # Core owns its -wal/-shm, which a read-only connection then shares.
    wal = path.with_name(path.name + '-wal').exists()
    db = sqlite3.connect(path.absolute().as_uri() + ('?mode=ro' if wal else '?immutable=1'), uri=True, timeout=30)
    try:
        return [sql for (sql,) in db.execute(
            "SELECT sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' "
            "ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1 ELSE 2 END, rowid")]
    finally:
        db.close()


def schema_digest(value):
    return hashlib.sha256(json.dumps(value, separators=(',', ':')).encode()).hexdigest()


def table_plan(definitions, statements):
    """Only new tables and their own indexes can be undone without rebuilding existing tables."""
    tables = []
    for sql in statements:
        table = re.match(r'CREATE TABLE ([a-zA-Z_]\w*)\s*\(', sql)
        index = re.match(r'CREATE INDEX \w+ ON (\w+)\s*\(', sql)
        if table:
            tables.append(table[1])
        else:
            require(index and index[1] in tables, 'only new tables and their indexes can be approved')
    require(tables and len(set(tables)) == len(tables), 'invalid new tables')
    return {'before': schema_digest(sorted(definitions)), 'tables': tables, 'statements': statements,
            'after': schema_digest(sorted(definitions + [sql.removesuffix(';') for sql in statements]))}


def change_tables(db, plan, *, undo):
    def definitions():
        return [row[0] for row in db.execute(
            "SELECT sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'")]

    db.execute('PRAGMA foreign_keys=ON')
    db.execute('BEGIN IMMEDIATE')
    try:
        original = definitions()
        observed = schema_digest(sorted(original))
        if undo and observed == plan['before']:
            db.rollback()
            return
        require(observed == plan['after' if undo else 'before'], 'Node schema changed after preflight')
        if undo:
            for table in reversed(plan['tables']):
                require(re.fullmatch(r'[a-zA-Z_]\w*', table), 'invalid table name')
                require(db.execute(f'SELECT 1 FROM "{table}" LIMIT 1').fetchone() is None,
                        'new table is not empty; preserve data for reconciliation')
                db.execute(f'DROP TABLE "{table}"')
        else:
            expected = table_plan(original, plan['statements'])
            require(all(plan[k] == value for k, value in expected.items()), 'inconsistent schema plan')
            for statement in plan['statements']:
                db.execute(statement)
        require(schema_digest(sorted(definitions())) == plan['before' if undo else 'after'], 'unexpected Node schema after repair')
        require(db.execute('PRAGMA quick_check(1)').fetchone() == ('ok',)
                and db.execute('PRAGMA foreign_key_check').fetchone() is None, 'Node database integrity check failed')
        db.commit()
    except BaseException:
        db.rollback()
        raise


def verify_baseline(config, plan):
    expected = table_plan(read_node_schema(config), plan['statements'])
    require(all(plan[k] == value for k, value in expected.items()), 'offline schema differs from preflight')


def offline_tables(config, plan, *, undo=False, check_only=False):
    """Keep the host lock in the parent. SQLite and all sidecars belong to the Node user."""
    import sqlite3
    from contextlib import closing
    path = checked_path(Path(config['data_dir']) / 'node.sqlite3')
    require(path.is_file() and path.stat().st_uid == config['uid'], 'unexpected Node database owner')
    child = os.fork()
    if child == 0:
        try:
            os.setgroups([])
            os.setresgid(config['gid'], config['gid'], config['gid'])
            os.setresuid(config['uid'], config['uid'], config['uid'])
            if check_only:
                verify_baseline(config, plan)
            else:
                with closing(sqlite3.connect(path.as_uri() + '?mode=rw', uri=True, isolation_level=None)) as db:
                    change_tables(db, plan, undo=undo)
        except BaseException as error:
            os.write(2, ('offline Node schema operation failed: ' + type(error).__name__ + '\n').encode())
            os._exit(1)
        os._exit(0)
    require(os.waitpid(child, 0)[1] == 0, 'offline Node schema operation failed; check journal before retrying')


def activate(config, image, tag, source, version, *, rehearsed_from=None, schema_plan=None):
    with deployment_lock():
        directory = deployment_dir(config, create=True)
        with activation_timing('host_image_preflight'):
            image_preflight(config, image, tag, source, version)
        current_path, journal_path = directory / 'current.json', directory / 'activation.json'
        pending = check_interrupted(config, journal_path)
        current = deployed_current(directory, pending)
        if rehearsed_from is not None:
            require(node_origin(config, current) == rehearsed_from,
                    'current Node release differs from the rehearsed predecessor')
        if schema_plan is not None:
            require(current and config['role'] == 'node' and rehearsed_from
                    and rehearsed_from['mode'] == 'upgrade' and current['tag'] != tag
                    and schema_plan['approval'] == schema_digest([current['source_sha'], source, schema_plan['statements']]),
                    'schema approval does not match the upgrade')
        fingerprint = hashlib.sha256(json.dumps([config, image, tag, source, version], sort_keys=True).encode()).hexdigest()
        if current and current['fingerprint'] == fingerprint:
            healthy(current)
            nginx_matches(config, current)
            return {'status': 'already_active', 'image': image, 'source_sha': source, 'version': version}
        if current:
            require(current['project'] == config['project'] and current['role'] == config['role'], 'current service ownership differs')
            if config['role'] in CORE_ROLES:
                running(current)
            else:
                healthy(current)
        release = directory / ('release-' + uuid.uuid4().hex)
        release.mkdir(mode=0o700)
        templates = (Path(__file__).resolve().parent / 'deploy/compose.yaml',
                     Path(__file__).resolve().parent.parent / 'deploy/compose.yaml')
        template = next((path for path in templates if path.is_file()), None)
        require(template is not None, 'deployment Compose template is missing')
        shutil.copyfile(template, release / 'compose.yaml')
        atomic_write(release / 'image.env', ('VIBEFACE_IMAGE=' + image + '\n').encode())
        write_json(release / 'runtime.json', compose_runtime(config, image, version, source, fingerprint))
        target = {'schema': 1, 'directory': str(release), 'project': config['project'], 'role': config['role'],
                  'image': image, 'tag': tag, 'source_sha': source, 'version': version, 'fingerprint': fingerprint}
        if config['role'] in CORE_ROLES:
            target['device_id'] = config['device_id']
        compose(target, 'config', '--quiet')
        journal = {'schema': 1, 'phase': 'prepared', 'config': config, 'target': target,
                   'previous': current}
        nginx_data = None
        if 'nginx_config' in config:
            nginx = checked_path(Path(config['nginx_config']))
            require(nginx.is_file() and nginx.stat().st_size <= 1024 * 1024, 'invalid nginx configuration file')
            command('nginx', '-t')
            old_nginx = nginx.read_bytes()
            nginx_data = transform_nginx(old_nginx.decode(), config).encode()
            target['nginx_sha256'] = hashlib.sha256(nginx_data).hexdigest()
            atomic_write(release / 'nginx.before', old_nginx)
            journal['nginx_backup'] = str(release / 'nginx.before')
        if config['role'] in CORE_ROLES:
            journal['identity_sha256'] = hashlib.sha256((Path(config['data_dir']) / 'identity.json').read_bytes()).hexdigest()
            if not current:
                units = units_using(config['data_dir'])
                require(not units, 'systemd units use the data directory; explicit migration is required: '
                        + ', '.join(units))
                stopped(target)
        write_json(journal_path, journal)
        try:
            if config['role'] in CORE_ROLES:
                with activation_timing('host_lease_and_stop'), lease(current):
                    if current:
                        journal['phase'] = 'stopping_previous'; write_json(journal_path, journal)
                        stop(current)
                with activation_timing('host_offline_backup'), node_lock(config):
                    backup_data(config, release / 'data.before.tar.gz')
                    if schema_plan is not None:
                        with tarfile.open(release / 'data.before.tar.gz', 'r:gz') as archive:
                            member = archive.getmember('node.sqlite3')
                            require(member.isfile() and member.size > 0, 'offline database backup is missing')
                            with archive.extractfile(member) as saved, (Path(config['data_dir']) / 'node.sqlite3').open('rb') as live:
                                require(hashlib.file_digest(saved, 'sha256').digest() == hashlib.file_digest(live, 'sha256').digest(),
                                        'offline database backup differs')
                        # Only arm undo after establishing ownership of the additions under node.lock.
                        offline_tables(config, schema_plan, check_only=True)
                        journal['schema_plan'] = schema_plan
                        write_json(journal_path, journal)
                        with activation_timing('host_offline_tables'):
                            offline_tables(config, schema_plan)
            elif current:
                with activation_timing('host_lease_and_stop'):
                    journal['phase'] = 'stopping_previous'; write_json(journal_path, journal)
                    stop(current)
            journal['phase'] = 'starting'; write_json(journal_path, journal)
            with activation_timing('host_container_start'):
                compose(target, 'up', '-d', '--no-build', '--pull', 'never', 'service')
            with activation_timing('host_readiness'):
                wait_healthy(target)
            if config['role'] in CORE_ROLES:
                require(hashlib.sha256((Path(config['data_dir']) / 'identity.json').read_bytes()).hexdigest()
                        == journal['identity_sha256'], 'new container changed the existing identity')
            with activation_timing('host_confirmation'):
                if nginx_data is not None:
                    journal['phase'] = 'switching_nginx'; write_json(journal_path, journal)
                    nginx_apply(config, nginx_data, Path(config['nginx_config']).stat())
                healthy(target)
                nginx_matches(config, target)
                write_json(current_path, target)
                journal['phase'] = 'confirmed'; write_json(journal_path, journal)
        except BaseException:
            with activation_timing('host_rollback'):
                rollback(journal, journal_path)
            raise
        prune(directory, release, current, image, keep_backup=schema_plan is not None)
        return {'status': 'activated', 'image': image, 'source_sha': source, 'version': version}


def prune(directory, release, previous, image, *, keep_backup=False):
    # A table upgrade retains its offline backup until the next confirmed release.
    for name in ('nginx.before',) if keep_backup else ('nginx.before', 'data.before.tar.gz'):
        (release / name).unlink(missing_ok=True)
    for old in directory.glob('release-*'):
        if old != release:
            shutil.rmtree(old)
    if previous and previous['image'] != image:
        docker('image', 'rm', previous['image'], check=False)


def self_test():
    import copy
    import io
    import tempfile
    from unittest.mock import patch

    code = ("import runpy, sys; timing = runpy.run_path(sys.argv[1])['activation_timing']; "
            "input(); exec(\"with timing('host_import'):\\n print('receipt')\")")
    with subprocess.Popen([sys.executable, '-B', '-c', code, __file__],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          text=True) as child:
        child.stderr.close()
        stdout, _ = child.communicate('start\n', timeout=5)
        assert child.returncode == 0 and stdout == 'receipt\n'

    manifest = {'project': 'fixture', 'fingerprint': 'pin', 'image': 'expected'}
    inspected = [{'Config': {'Labels': {'com.docker.compose.project': 'fixture',
                                        'com.docker.compose.service': 'service',
                                        'dev.vibeface.deployment': 'pin'}}, 'Image': 'other'}]
    with patch(__name__ + '.containers', return_value=['a' * 64]), patch.object(time, 'sleep') as pause:
        with patch(__name__ + '.docker', return_value=json.dumps(inspected)) as probe:
            with TestCase().assertRaisesRegex(ValueError, r'^new container did not become healthy \(last check: container_image\)$'):
                wait_healthy(manifest)
            assert probe.call_count == pause.call_count == 45
        inspected[0]['Image'] = 'expected'
        for state, expected in (
            ({'Status': 'exited', 'ExitCode': 137, 'OOMKilled': True, 'Error': 'never publish this'},
             'container_state; state=exited, exit_code=137, oom_killed=true'),
            ({'Status': 'restarting', 'ExitCode': 'invalid', 'OOMKilled': 1},
             'container_state; state=restarting'),
            ({'Status': 'untrusted diagnostic detail', 'ExitCode': 0}, 'container_state'),
        ):
            pause.reset_mock()
            inspected[0]['State'] = state
            with patch(__name__ + '.docker', return_value=json.dumps(inspected)) as probe:
                with TestCase().assertRaises(ValueError) as timeout:
                    wait_healthy(manifest)
                assert str(timeout.exception) == f'new container did not become healthy (last check: {expected})'
                assert probe.call_count == pause.call_count == 45
        with patch(__name__ + '.docker', side_effect=ValueError('untrusted diagnostic detail')):
            with TestCase().assertRaisesRegex(ValueError, r'^new container did not become healthy \(last check: status_unavailable\)$'):
                wait_healthy(manifest)

    def saved_archive(path, images=1, tamper=False):
        """Write the OCI layout `docker save` exports; return its config ID, manifest ID and archive digest."""
        config = b'{"architecture":"amd64","os":"linux","rootfs":{"type":"layers","diff_ids":[]}}'
        config_id = 'sha256:' + hashlib.sha256(config).hexdigest()
        manifest = json.dumps({'schemaVersion': 2, 'mediaType': IMAGE_MANIFEST_TYPES[0],
                               'config': {'mediaType': 'application/vnd.oci.image.config.v1+json',
                                          'digest': config_id, 'size': len(config)}, 'layers': []}).encode()
        manifest_id = 'sha256:' + hashlib.sha256(manifest).hexdigest()
        entries = {'oci-layout': b'{"imageLayoutVersion":"1.0.0"}',
                   'index.json': json.dumps({'schemaVersion': 2, 'manifests': [
                       {'mediaType': IMAGE_MANIFEST_TYPES[0], 'digest': manifest_id, 'size': len(manifest)}]}).encode(),
                   'manifest.json': json.dumps([{'Config': 'blobs/sha256/' + config_id[7:], 'RepoTags': None,
                                                 'Layers': []}] * images).encode(),
                   'blobs/sha256/' + config_id[7:]: config,
                   'blobs/sha256/' + manifest_id[7:]: manifest + (b' ' if tamper else b'')}
        with tarfile.open(path, 'w:gz') as bundle:
            for name, data in entries.items():
                member = tarfile.TarInfo(name)
                member.size = len(data)
                bundle.addfile(member, io.BytesIO(data))
        return config_id, manifest_id, hashlib.sha256(path.read_bytes()).hexdigest()

    with tempfile.TemporaryDirectory() as temporary:
        archive = Path(temporary).resolve() / 'image.tar.gz'
        imported, manifest_id, digest = saved_archive(archive)
        # The classic store reports the configuration digest, the containerd store the manifest digest.
        for loaded in (imported, manifest_id):
            with patch(__name__ + '.docker', return_value='Loaded image ID: ' + loaded) as load:
                assert import_image(str(archive), digest, imported) == loaded
                load.assert_called_once_with('load', '--input', str(archive), timeout=300)
        with patch(__name__ + '.docker', return_value='Loaded image ID: sha256:' + 'c' * 64):
            with TestCase().assertRaises(ValueError, msg='accepted an image the archive does not prove'):
                import_image(str(archive), digest, imported)
        with patch(__name__ + '.docker') as load:
            for checksum, pin in (('0' * 64, imported), (digest, 'sha256:' + 'b' * 64), (digest, manifest_id)):
                with TestCase().assertRaises(ValueError, msg='imported an unverified archive'):
                    import_image(str(archive), checksum, pin)
            for options in ({'tamper': True}, {'images': 2}):
                other = Path(temporary).resolve() / 'other.tar.gz'
                pin, _, checksum = saved_archive(other, **options)
                with TestCase().assertRaises(ValueError, msg='accepted an archive that does not prove one image'):
                    import_image(str(other), checksum, pin)
            load.assert_not_called()
        for result in ('Loaded image: moving:tag', 'Loaded image ID: ' + imported + '\nLoaded image ID: ' + imported):
            with patch(__name__ + '.docker', return_value=result):
                with TestCase().assertRaises(ValueError, msg='accepted an ambiguous imported image'):
                    import_image(str(archive), digest, imported)
        settings = Path(temporary).resolve() / 'config.json'
        settings.write_text(json.dumps({'project': 'official-app', 'role': 'app',
                                       'deploy_dir': '/srv/service-control/app', 'listen': '127.0.0.1:8088',
                                       'nginx_config': '/etc/nginx/conf.d/app.conf',
                                       'server_name': 'app.example.invalid'}))
        arguments = ['deploy-activate.py', '--config', str(settings), '--tag', 'app-v0.0.1',
                     '--version', '0.0.1', '--source-sha', 'a' * 40, '--archive', str(archive)]
        for pin, checksum, loaded, accepted in (
                (imported, digest, 'Loaded image ID: ' + imported, imported),
                (imported, digest, 'Loaded image ID: ' + manifest_id, manifest_id),
                ('sha256:' + 'b' * 64, digest, 'Loaded image ID: ' + imported, None),
                (imported, digest, 'Loaded image ID: sha256:' + 'c' * 64, None),
                (imported, '0' * 64, 'Loaded image ID: ' + imported, None),
                (imported, digest, 'Loaded image: moving:tag', None),
                (imported, digest, 'Loaded image ID: ' + imported + '\nLoaded image ID: ' + imported, None)):
            with patch.object(sys, 'argv', arguments + ['--image', pin, '--archive-sha256', checksum]), \
                    patch(__name__ + '.docker', return_value=loaded) as load, \
                    patch(__name__ + '.activate', return_value={}) as activation, \
                    patch('builtins.print') as printed, patch('os.write') as phase_log:
                try:
                    main()
                except ValueError:
                    assert not accepted, 'matching pinned archive was refused'
                else:
                    assert accepted, 'CLI activated an archive that differs from its pins'
                if accepted:
                    # Activation runs under the ID this host's store gave the pinned image.
                    activation.assert_called_once_with(json.loads(settings.read_text()), accepted,
                                       'app-v0.0.1', 'a' * 40, '0.0.1')
                else:
                    activation.assert_not_called()
                if checksum != digest:
                    load.assert_not_called()
                outcome = 'success' if accepted else 'error'
                assert phase_log.call_count == 1
                fd, line = phase_log.call_args.args
                assert fd == sys.stderr.fileno()
                assert re.fullmatch(rf'deploy-phase phase=host_import outcome={outcome} seconds=[0-9]+[.][0-9]{{3}}\n',
                                    line.decode('ascii')), line
                assert [call.args for call in printed.call_args_list] == ([('{}',)] if accepted else [])
    config = {'project': 'official-node', 'role': 'node', 'deploy_dir': '/srv/service-control/node',
              'listen': '0.0.0.0:4792', 'data_dir': '/var/lib/official-node', 'tls_dir': '/etc/official-node/tls',
              'device_id': 'a' * 64,
              'uid': 1001, 'gid': 1001}
    app = {'project': 'official-app', 'role': 'app', 'deploy_dir': '/srv/service-control/app',
           'listen': '127.0.0.1:8088', 'nginx_config': '/etc/nginx/conf.d/app.conf',
           'server_name': 'app.example.invalid'}
    validate_config(config); validate_config(app)
    for base, field, value in ((config, 'data_dir', '/var/lib/../other'), (config, 'uid', 0),
                               (config, 'tls_dir', None), (config, 'tls_dir', '/var/lib/official-node/tls'),
                               (config, 'tls_dir', '/srv/service-control/node'),
                               (config, 'listen', '127.0.0.1:4792'), (config, 'device_id', 'wrong'),
                               (config, 'legacy_service', 'official-node.service'),
                               (config, 'maintenance_socket', '/tmp/private-node/maintenance.sock'),
                               (config, 'node_url', 'https://203.0.113.7:4792'),
                               (app, 'listen', '0.0.0.0:8088'), (app, 'node_url', 'https://203.0.113.7:4792'),
                               (app, 'legacy_service', 'official-node.service')):
        bad = {key: item for key, item in dict(base, **{field: value}).items() if item is not None}
        with TestCase().assertRaises(ValueError, msg=field):
            validate_config(bad)
    runtime = compose_runtime(config, 'sha256:' + 'b' * 64, '1.0.0', 'c' * 40, 'd' * 64)['services']['service']
    assert runtime['network_mode'] == 'host' and runtime['user'] == '1001:1001'
    assert runtime['volumes'][0]['bind']['create_host_path'] is False
    assert runtime['environment']['VIBEFACE_ROLE'] == 'node'
    assert runtime['ulimits'] == {'nofile': {'soft': 65536, 'hard': 65536}}
    assert [(v['source'], v['target'], v.get('read_only')) for v in runtime['volumes'][1:]] == [
        ('/etc/official-node/tls/tls-cert.pem', '/data/tls-cert.pem', True),
        ('/etc/official-node/tls/tls-key.pem', '/data/tls-key.pem', True)]
    nginx = '''server { listen 80; server_name app.example.invalid; return 301 https://$host$request_uri; }
server {
    listen 443 ssl;
    server_name app.example.invalid;
    root /srv/static-old;
    add_header Content-Security-Policy "old policy" always;
    add_header X-Vibeface-Source old;
    location = /api/client { return 404; }
    location = /api/info { return 404; }
    location = /sdk.v1.js { return 404; }
    location = /manifest.webmanifest { types {} default_type application/manifest+json; try_files $uri =404; }
    location ^~ /assets/ { try_files $uri =404; }
    location ~* \\.(?:js|wasm|css|woff2?|svg|png|ico|json|webmanifest)$ { try_files $uri =404; }
    location / { try_files $uri $uri/ /_shell.html; }
}
'''
    updated = transform_nginx(nginx, app)
    assert 'old policy' not in updated and 'X-Vibeface-Source old' not in updated and 'try_files' not in updated
    assert 'location = /sdk.v1.js { return 404; }' in updated and 'location = /api/client { return 404; }' in updated
    assert 'proxy_pass https://' not in updated and '/api/decision' not in updated
    assert transform_nginx(updated, app) == updated == transform_nginx(nginx, dict(app, role='www'))
    for selector in ('location = /favicon.ico { alias /old/icon.ico; }',
                     'location /old/ { include /old/static.conf; }', 'location /old/ {}',
                     'location = /api/decision { proxy_pass https://203.0.113.7:4792; }',
                     'location ^~ /bootstrap/ { proxy_pass http://127.0.0.1:4900; }',
                     'location ~ ^/(relay|ping|generate_204)$ { proxy_pass http://127.0.0.1:3340; }'):
        with TestCase().assertRaises(ValueError, msg='unknown static route accepted'):
            transform_nginx(nginx.replace('location / {', selector + '\n    location / {', 1), app)
    mcp_common = (
        'proxy_pass https://node.vibeface.dev:4792; proxy_http_version 1.1; '
        'proxy_ssl_server_name on; proxy_ssl_name node.vibeface.dev; proxy_ssl_verify on; '
        'proxy_ssl_trusted_certificate /etc/ssl/certs/ca-certificates.crt; '
        'proxy_ssl_verify_depth 3; proxy_ssl_protocols TLSv1.2 TLSv1.3; '
        'proxy_set_header Host vibeface.dev; proxy_set_header Connection ""; '
        'proxy_buffering off; proxy_intercept_errors off; proxy_cache off;'
    )
    mcp_proxy = (
        f'location = /mcp {{ {mcp_common} proxy_read_timeout 120s; }}\n    '
        f'location ^~ /oauth/ {{ {mcp_common} }}\n    '
        f'location = /.well-known/oauth-protected-resource {{ {mcp_common} }}\n    '
        f'location = /.well-known/oauth-protected-resource/mcp {{ {mcp_common} }}\n    '
        f'location = /.well-known/oauth-authorization-server {{ {mcp_common} }}\n    '
    )
    www_with_mcp = nginx.replace('location / {', mcp_proxy + 'location / {', 1)
    www_updated = transform_nginx(www_with_mcp, dict(app, role='www'))
    assert 'location = /mcp { proxy_pass https://node.vibeface.dev:4792;' in www_updated
    assert 'location ^~ /oauth/ { proxy_pass https://node.vibeface.dev:4792;' in www_updated
    with TestCase().assertRaises(ValueError, msg='app role accepted MCP proxy location'):
        transform_nginx(www_with_mcp, app)
    with TestCase().assertRaises(ValueError, msg='www role accepted unexpected MCP upstream'):
        transform_nginx(www_with_mcp.replace('https://node.vibeface.dev:4792', 'https://evil.example:4792', 1), dict(app, role='www'))
    for bad in (nginx.replace('app.example.invalid', 'other.example.invalid'), nginx + '\nserver {',
                nginx.replace('location / {', 'include /old/routes.conf; location / {', 1),
                nginx.replace('location = /api/client { return 404; }',
                              'location = /api/client { proxy_pass http://127.0.0.1:4900; }', 1)):
        with TestCase().assertRaises(ValueError, msg='invalid nginx configuration accepted'):
            transform_nginx(bad, app)
    previous_manifest = {'project': 'owned', 'fingerprint': 'old-config', 'image': 'sha256:' + 'b' * 64}
    actual_container = {'Config': {'Labels': {'com.docker.compose.project': 'owned',
                        'com.docker.compose.service': 'service', 'dev.vibeface.deployment': 'new-config'}},
                        'Image': previous_manifest['image'], 'State': {'Running': True}}
    with patch(__name__ + '.containers', return_value=['c' * 64]), \
            patch(__name__ + '.docker', return_value=json.dumps([actual_container])):
        assert not restored_previous(previous_manifest), 'same image with changed config treated as restored'
        actual_container['Config']['Labels']['dev.vibeface.deployment'] = 'old-config'
    with patch(__name__ + '.containers', return_value=['c' * 64]), \
            patch(__name__ + '.docker', return_value=json.dumps([actual_container])), \
            patch(__name__ + '.wait_healthy') as waiting:
        assert restored_previous(previous_manifest)
        waiting.assert_called_once_with(previous_manifest)
    events = []
    artifact_root = Path(__file__).resolve().parent.parent / '.artifacts'
    artifact_root.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=artifact_root, prefix='activate-check-') as temporary:
        directory = Path(temporary)
        nginx_file = directory / 'nginx.conf'; nginx_file.write_text('confirmed')
        nginx_state = {'nginx_sha256': hashlib.sha256(b'confirmed').hexdigest()}
        nginx_matches({'nginx_config': str(nginx_file)}, nginx_state)
        nginx_file.write_text('drifted')
        with TestCase().assertRaises(ValueError, msg='nginx drift reported as already active'):
            nginx_matches({'nginx_config': str(nginx_file)}, nginx_state)
        state = {'schema': 1, 'phase': 'starting', 'target': {'project': 'owned'}, 'config': {'role': 'app'},
                 'previous': {'project': 'previous'}}
        with patch(__name__ + '.restored_previous', return_value=False), \
                patch(__name__ + '.previous_stopped', return_value=False), \
                patch(__name__ + '.stop', side_effect=lambda target: events.append('stop-new')), \
                patch(__name__ + '.compose', side_effect=lambda *a: events.append('start-previous')), \
                patch(__name__ + '.wait_healthy', side_effect=lambda *a: events.append('check-previous')):
            rollback(copy.deepcopy(state), directory / 'activation.json')
        assert events == ['stop-new', 'start-previous', 'check-previous']
        assert read_json(directory / 'activation.json')['phase'] == 'rolled_back'
        assert read_json(directory / 'current.json') == state['previous']
        events.clear()
        with patch(__name__ + '.restored_previous', return_value=True), \
                patch(__name__ + '.stop', side_effect=lambda *a: events.append('unsafe-stop')), \
                patch(__name__ + '.compose', side_effect=lambda *a: events.append('unsafe-restart')):
            rollback(copy.deepcopy(state), directory / 'activation.json')
        assert not events and read_json(directory / 'activation.json')['phase'] == 'rolled_back'
        events.clear()
        with patch(__name__ + '.restored_previous', return_value=False), \
                patch(__name__ + '.previous_stopped', return_value=True), \
                patch(__name__ + '.stop', side_effect=lambda *a: events.append('unsafe-stop')), \
                patch(__name__ + '.compose', side_effect=lambda *a: events.append('start-previous')), \
                patch(__name__ + '.wait_healthy', side_effect=lambda *a: events.append('check-previous')):
            rollback(copy.deepcopy(state), directory / 'activation.json')
        assert events == ['start-previous', 'check-previous']
        events.clear()
        with patch(__name__ + '.stop', side_effect=lambda target: events.append('unsafe-stop')):
            rollback(dict(state, phase='prepared'), directory / 'activation.json')
        assert not events
        events.clear()
        with lease(None) as health:
            assert health is None
        fresh_data = directory / 'fresh'; fresh_data.mkdir()
        (fresh_data / 'identity.json').write_text('fresh'); (fresh_data / 'node.lock').touch()
        fresh_state = dict(state, previous=None, config=dict(config, data_dir=str(fresh_data)),
                           identity_sha256=hashlib.sha256(b'fresh').hexdigest())
        with patch(__name__ + '.stop', side_effect=lambda target: events.append('stop-new')), \
                patch(__name__ + '.command', side_effect=lambda *a, **k: events.append('unsafe-systemctl')), \
                patch(__name__ + '.compose', side_effect=lambda *a: events.append('unsafe-start')):
            rollback(fresh_state, directory / 'activation.json')
        assert events == ['stop-new'] and not (directory / 'current.json').exists()
        assert read_json(directory / 'activation.json')['phase'] == 'rolled_back'
        events.clear()
        with patch(__name__ + '.restored_previous', return_value=False), \
                patch(__name__ + '.previous_stopped', return_value=False), \
                patch(__name__ + '.stop', side_effect=ValueError('new process still running')), \
                patch(__name__ + '.compose', side_effect=lambda *a: events.append('unsafe-start')):
            try:
                rollback(copy.deepcopy(state), directory / 'activation.json')
            except ValueError:
                pass
        assert not events
        tls = directory / 'tls'; tls.mkdir(); tls.chmod(0o750)
        (tls / 'tls-cert.pem').write_text('cert'); (tls / 'tls-cert.pem').chmod(0o644)
        (tls / 'tls-key.pem').write_text('key'); (tls / 'tls-key.pem').chmod(0o640)
        owned = dict(config, tls_dir=str(tls), gid=os.getegid())
        assert tls_directory(owned, owner=os.geteuid()) == tls
        for unsafe in (lambda: (tls / 'tls-key.pem').chmod(0o660), lambda: (tls / 'tls-key.pem').chmod(0o644),
                       lambda: tls.chmod(0o770), lambda: owned.update(gid=os.getegid() + 1)):
            unsafe()
            with TestCase().assertRaises(ValueError, msg='TLS files the Node could change or not read accepted'):
                tls_directory(owned, owner=os.geteuid())
            tls.chmod(0o750); (tls / 'tls-key.pem').chmod(0o640); owned['gid'] = os.getegid()
        with TestCase().assertRaises(ValueError, msg='TLS files owned by a different account accepted'):
            tls_directory(owned, owner=0 if os.geteuid() != 0 else 1)
        units = directory / 'units'; (units / 'old.service.d').mkdir(parents=True)
        (units / 'other.service').write_text('[Service]\nExecStart=/usr/bin/node --data-dir /var/lib/official-node2\n')
        assert units_using('/var/lib/official-node', [str(units)]) == []
        (units / 'old.service.d' / 'data.conf').write_text('[Service]\nWorkingDirectory=/var/lib/official-node\n')
        (units / 'old.service').write_text('[Service]\nExecStart=/usr/bin/node --data-dir=/var/lib/official-node/\n')
        assert units_using('/var/lib/official-node', [str(units)]) == [
            str(units / 'old.service'), str(units / 'old.service.d' / 'data.conf')]
        data = directory / 'data'; data.mkdir(); (data / 'identity.json').write_text('keep')
        (data / 'escape').symlink_to(directory)
        with TestCase().assertRaises(ValueError, msg='backup followed a symbolic link'):
            backup_data({'data_dir': str(data)}, directory / 'backup.tar.gz')
        assert (data / 'identity.json').read_text() == 'keep'
        (data / 'escape').unlink()
        (data / 'nested').mkdir(); (data / 'nested' / 'node.sqlite3').write_bytes(b'rows' * 1024)
        with patch.object(tarfile, 'open', wraps=tarfile.open) as opened:
            backup_data({'data_dir': str(data)}, directory / 'fast.tar.gz')
        assert opened.call_args.kwargs['compresslevel'] == 1, 'offline backup must use fast compression'
        assert stat.S_IMODE((directory / 'fast.tar.gz').stat().st_mode) == 0o600
        with tarfile.open(directory / 'fast.tar.gz', 'r:gz') as archive:
            assert archive.extractfile('identity.json').read() == b'keep'
            assert archive.extractfile('nested/node.sqlite3').read() == b'rows' * 1024
    with tempfile.TemporaryDirectory() as temporary:
        directory = Path(temporary)
        old, new = directory / 'release-old', directory / 'release-new'
        for release in (old, new):
            release.mkdir()
            for name in ('compose.yaml', 'nginx.before', 'data.before.tar.gz'):
                (release / name).write_text(name)
        with patch(__name__ + '.docker') as remove:
            prune(directory, new, {'image': 'sha256:old'}, 'sha256:new')
        assert sorted(path.name for path in directory.iterdir()) == ['release-new']
        assert [path.name for path in new.iterdir()] == ['compose.yaml'], 'confirmed release keeps no backups'
        remove.assert_called_once_with('image', 'rm', 'sha256:old', check=False)
    with tempfile.TemporaryDirectory() as temporary:
        directory = Path(temporary)
        config = {'role': 'node', 'project': 'official-node', 'device_id': 'b' * 64,
                  'deploy_dir': str(directory), 'data_dir': '/srv/node/data'}
        old = {'schema': 1, 'role': 'node', 'project': config['project'], 'device_id': config['device_id'],
               'tag': 'core-v0.0.1-hourly.20261201150000', 'version': '0.0.1-hourly.20261201150000', 'source_sha': 'a' * 40}
        expected = {'mode': 'upgrade', 'tag': old['tag'], 'source_sha': old['source_sha']}
        from contextlib import nullcontext
        with patch(__name__ + '.deployment_lock', side_effect=nullcontext), \
                patch(__name__ + '.deployment_dir', return_value=directory), \
                patch(__name__ + '.units_using', return_value=[]), \
                patch(__name__ + '.running') as probe, patch(__name__ + '.image_preflight'), \
                patch(__name__ + '.rollback') as recover, patch(__name__ + '.stop') as stop_container:
            assert read_node_origin(config) == {'mode': 'first_install'}
            legacy = dict(old, tag='core-v0.0.1-hourly.2026120115', version='0.0.1-hourly.2026120115')
            write_json(directory / 'current.json', legacy)
            assert read_node_origin(config) == {'mode': 'upgrade', 'tag': legacy['tag'], 'source_sha': legacy['source_sha']}
            malformed = dict(old, tag='core-v0.0.1-..', version='0.0.1-..')
            write_json(directory / 'current.json', malformed)
            with TestCase().assertRaisesRegex(ValueError, 'invalid current Node release identity'):
                read_node_origin(config)
            write_json(directory / 'current.json', old)
            probe.reset_mock()
            assert read_node_origin(config) == expected
            probe.assert_called_once_with(old)
            for origin in ({'mode': 'first_install'}, dict(expected, source_sha='c' * 40)):
                with TestCase().assertRaisesRegex(ValueError, 'differs from the rehearsed predecessor'):
                    activate(config, 'sha256:' + 'd' * 64, 'core-v0.0.1', 'c' * 40, '0.0.1', rehearsed_from=origin)
            journal = directory / 'activation.json'
            current_path = directory / 'current.json'
            for recorded in ({'phase': 'confirmed', 'previous': None}, {'phase': 'rolled_back', 'previous': old}):
                write_json(journal, {'schema': 1, 'config': config, **recorded})
                for damaged in (None, 'null', '{}'):
                    current_path.unlink(missing_ok=True)
                    if damaged is not None:
                        current_path.write_text(damaged)
                    for operation in (lambda: read_node_origin(config),
                                      lambda: activate(config, 'sha256:' + 'd' * 64, 'core-v0.0.1',
                                                       'c' * 40, '0.0.1', rehearsed_from={'mode': 'first_install'})):
                        with TestCase().assertRaisesRegex(ValueError, 'invalid current deployment receipt|managed deployment history'):
                            operation()
            current_path.unlink(missing_ok=True)
            write_json(journal, {'schema': 1, 'config': config, 'phase': 'rolled_back', 'previous': None})
            assert read_node_origin(config) == {'mode': 'first_install'}
            assert not list(directory.glob('release-*'))
            write_json(journal, {'schema': 1, 'config': config, 'phase': 'starting'})
            with TestCase().assertRaisesRegex(ValueError, 'interrupted activation was rolled back'):
                read_node_origin(config)
            recover.assert_called_once()
            stop_container.assert_not_called()
    with tempfile.TemporaryDirectory() as temporary:
        import sqlite3
        database = Path(temporary) / 'node.sqlite3'
        db = sqlite3.connect(database)
        db.executescript('PRAGMA journal_mode=WAL; CREATE TABLE t (id text PRIMARY KEY, v text NULL); '
                         'CREATE INDEX t_v ON t (v); INSERT INTO t VALUES (1, 2);')
        db.close()
        before, listing = database.read_bytes(), sorted(Path(temporary).iterdir())
        assert read_node_schema({'role': 'node', 'data_dir': temporary}) == [
            'CREATE TABLE t (id text PRIMARY KEY, v text NULL)', 'CREATE INDEX t_v ON t (v)']
        assert database.read_bytes() == before, 'reading the Node schema wrote to the database'
        assert sorted(Path(temporary).iterdir()) == listing, 'reading the Node schema left files beside the database'
        with TestCase().assertRaisesRegex(ValueError, 'does not exist'):
            read_node_schema({'role': 'node', 'data_dir': str(Path(temporary) / 'absent')})
    with tempfile.TemporaryDirectory() as temporary:
        import sqlite3
        from contextlib import closing
        data = Path(temporary).resolve()
        with closing(sqlite3.connect(data / 'node.sqlite3', isolation_level=None)) as db:
            db.executescript("PRAGMA journal_mode=WAL; CREATE TABLE original(id TEXT); INSERT INTO original VALUES('kept');")
            before = read_node_schema({'role': 'node', 'data_dir': str(data)})
            statements = ['CREATE TABLE extra (id TEXT PRIMARY KEY);', 'CREATE INDEX by_id ON extra (id);']
            plan = table_plan(before, statements)
            with TestCase().assertRaises(ValueError):
                table_plan(before, ['ALTER TABLE original ADD COLUMN x TEXT;'])
            with TestCase().assertRaises(ValueError):
                table_plan(before, ['CREATE INDEX by_id ON original (id);'])
            with TestCase().assertRaises(ValueError):
                change_tables(db, dict(plan, before='stale'), undo=False)
            with TestCase().assertRaises(sqlite3.Error):
                change_tables(db, table_plan(before, statements + [statements[1]]), undo=False)
            assert read_node_schema({'role': 'node', 'data_dir': str(data)}) == before
            fixture = {'role': 'node', 'data_dir': str(data)}
            verify_baseline(fixture, plan)
            change_tables(db, plan, undo=False)
            with TestCase().assertRaisesRegex(ValueError, 'offline schema differs'):
                verify_baseline(fixture, plan)
            db.execute("INSERT INTO extra VALUES('new')")
            with TestCase().assertRaisesRegex(ValueError, 'not empty'):
                change_tables(db, plan, undo=True)
            assert db.execute('SELECT * FROM extra').fetchall() == [('new',)]
            db.execute('DELETE FROM extra')
            change_tables(db, plan, undo=True)
            change_tables(db, plan, undo=True)
            assert db.execute('SELECT * FROM original').fetchall() == [('kept',)]
            assert read_node_schema({'role': 'node', 'data_dir': str(data)}) == before
    print('deployment activation self-test passed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--self-test', action='store_true')
    parser.add_argument('--config', help='Private JSON file, or - for standard input')
    parser.add_argument('--image', help='Already imported sha256 image ID')
    parser.add_argument('--archive', help='Import this verified image archive before activation')
    parser.add_argument('--archive-sha256')
    parser.add_argument('--tag')
    parser.add_argument('--source-sha')
    parser.add_argument('--version')
    parser.add_argument('--node-origin', action='store_true')
    parser.add_argument('--node-schema', action='store_true')
    parser.add_argument('--rehearsed-from', type=json.loads)
    parser.add_argument('--schema-plan', type=json.loads)
    args = parser.parse_args()
    if args.self_test:
        self_test(); return
    require(args.config, 'deployment configuration is required')
    raw = sys.stdin.buffer.read(65537) if args.config == '-' else checked_path(Path(args.config)).read_bytes()
    require(len(raw) <= 65536, 'deployment configuration is too large')
    config = validate_config(json.loads(raw))
    if args.node_schema:
        require(not any((args.node_origin, args.image, args.tag, args.source_sha, args.version, args.archive,
                         args.archive_sha256, args.rehearsed_from, args.schema_plan)), 'unexpected options for Node schema')
        if os.geteuid() == 0:
            # Any -wal/-shm SQLite creates must belong to the Node account, never root.
            os.setgroups([])
            os.setresgid(config['gid'], config['gid'], config['gid'])
            os.setresuid(config['uid'], config['uid'], config['uid'])
        print(json.dumps(read_node_schema(config)))
        return
    if args.node_origin:
        require(not any((args.image, args.tag, args.source_sha, args.version, args.archive,
                         args.archive_sha256, args.rehearsed_from, args.schema_plan)), 'unexpected options for Node origin')
        print(json.dumps(read_node_origin(config)))
        return
    require(all((args.image, args.tag, args.source_sha, args.version)), 'all activation pins are required')
    require(re.fullmatch(IMAGE, args.image) and re.fullmatch(r'[0-9a-f]{40}', args.source_sha)
            and re.fullmatch(VERSION, args.version), 'invalid activation pins')
    if args.rehearsed_from is not None:
        require(config['role'] == 'node' and isinstance(args.rehearsed_from, dict), 'invalid rehearsed predecessor')
    if args.schema_plan is not None:
        require(config['role'] == 'node' and args.rehearsed_from, 'schema plan requires a Node upgrade')
    expected_tag = {'node': 'core-v', 'app': 'app-v', 'www': 'www-v'}[config['role']] + args.version
    require(args.tag == expected_tag, 'tag and version differ')
    require(bool(args.archive) == bool(args.archive_sha256), 'archive and its digest must be supplied together')
    image = args.image
    if args.archive:
        # A containerd-store host names the pinned image by its manifest digest; activate it under that local ID.
        with activation_timing('host_import'):
            image = import_image(args.archive, args.archive_sha256, args.image)
    origin = {} if args.rehearsed_from is None else {'rehearsed_from': args.rehearsed_from}
    if args.schema_plan is not None:
        origin['schema_plan'] = args.schema_plan
    print(json.dumps(activate(config, image, args.tag, args.source_sha, args.version, **origin)))


if __name__ == '__main__':
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
        sys.exit('activation failed: ' + str(error) if isinstance(error, ValueError) else 'activation failed: ' + type(error).__name__)
