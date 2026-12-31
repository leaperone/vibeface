#!/usr/bin/env python3
"""Build verified deployment images and activate them through a pinned SSH host."""

import sys
sys.dont_write_bytecode = True
import release_archive
import release_format
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager, suppress
import gzip
import json
import os
from pathlib import Path
import re
import runpy
import shlex
import shutil
import sqlite3
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid

import deploy
import schema_additive

from unittest import TestCase

ROOT = Path(__file__).resolve().parent.parent


def checked(args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def image_id(image):
    value = subprocess.check_output(['docker', 'image', 'inspect', '--format', '{{.Id}}', image], text=True).strip()
    release_format.require(re.fullmatch(r'sha256:[0-9a-f]{64}', value), 'invalid Docker image identity')
    return value


def export_image(archive, identity, *, smoke=None):
    with subprocess.Popen(['docker', 'save', identity], stdout=subprocess.PIPE) as process:
        def write_archive():
            try:
                with gzip.open(archive, 'wb', compresslevel=6) as compressed:
                    shutil.copyfileobj(process.stdout, compressed)
            except BaseException:
                process.kill()
                raise
            finally:
                process.stdout.close()
            release_format.require(process.wait() == 0, 'cannot export container image')
            # The host proves the archive the same way before docker load.
            runpy.run_path(str(ROOT / 'scripts/deploy-activate.py'))['archive_images'](archive, identity)

        try:
            if smoke is None:
                return write_archive()
            with ThreadPoolExecutor(max_workers=1) as pool:
                try:
                    saved = pool.submit(write_archive)
                    smoke()
                    saved.result()
                except BaseException:
                    process.kill()
                    raise
        finally:
            if process.poll() is None:
                process.kill()


def build(service, tag, output, *, export_archive=True):
    output = Path(output).resolve()
    info = deploy.prepare(service, tag, output)
    images = {}
    for component in ('core', 'app', 'www'):
        context = output / component
        if not context.exists():
            continue
        shutil.copy2(ROOT / 'deploy/runtime.py', context / 'runtime.py')
        shutil.copy2(ROOT / 'scripts/release_component_identity.py', context / 'release_component_identity.py')
        if component == 'core':
            shutil.copy2(ROOT / 'config/public-bootstrap.json', context / 'public-bootstrap.json')
            dockerfile = ROOT / 'deploy/core.Dockerfile'
        else:
            checked([sys.executable, '-B', str(ROOT / 'deploy/static-config.py'),
                     '--role', component, '--component', str(context / 'component'),
                     '--output', str(context / 'nginx.conf')])
            dockerfile = ROOT / 'deploy/static.Dockerfile'
        name = f"vibeface-{component}:{info['source_sha']}"
        arguments = ['--build-arg', 'STATIC_ROOT=site'] if component == 'www' else []
        checked(['docker', 'build', '--platform', 'linux/amd64', *arguments, '--file', str(dockerfile),
                 '--label', f"org.opencontainers.image.revision={info['source_sha']}",
                 '--label', f"org.opencontainers.image.version={info['version']}",
                 '--tag', name, str(context)])
        identity = image_id(name)
        images[component] = identity
        if component == 'core':
            version = subprocess.check_output(['docker', 'run', '--rm', '--platform', 'linux/amd64',
                                              '--entrypoint', '/opt/vibeface/vibeface-core', identity,
                                              '--version'], text=True).strip()
            release_format.require(version == 'vibeface-core ' + info['version'], 'container Core version mismatch')
            refused = subprocess.run(['docker', 'run', '--rm', '--platform', 'linux/amd64', identity],
                                     capture_output=True, timeout=60)
            release_format.require(refused.returncode != 0, 'Core container initialized missing deployment data')
            if export_archive:
                archive = output / 'core.image.tar.gz'
                # The image is already pinned, but do not expose its archive until smoke also passes.
                with tempfile.TemporaryDirectory(dir=output, prefix='pending-core-') as temporary:
                    pending = Path(temporary) / archive.name
                    export_image(pending, identity, smoke=lambda: core_smoke(identity, info, output))
                    pending.replace(archive)
                continue
            core_smoke(identity, info, output)
        else:
            checked(['docker', 'run', '--rm', '--platform', 'linux/amd64', '--entrypoint', 'nginx', identity, '-t'])
            static_smoke(identity, context / 'component', component, info['source_sha'])
        if not export_archive:
            continue
        archive = output / f'{component}.image.tar.gz'
        export_image(archive, identity)
    info['images'] = images
    (output / 'deployment.json').write_text(json.dumps(info, indent=2) + '\n')
    return info


def core_smoke(identity, info, output):
    volume = 'vibeface-deploy-check-' + uuid.uuid4().hex
    def docker(*args, **kwargs):
        return subprocess.check_output(['docker', *args], text=True, **kwargs)
    tls = volume + '-tls'
    docker('volume', 'create', volume)
    docker('volume', 'create', tls)
    container = None
    base = ['--platform', 'linux/amd64', '--network', 'none', '-v', volume + ':/data']
    try:
        # The official node's shape, offline; the runtime guard refuses anything less bounded.
        gateway = 'https://127.0.0.1:4793'
        options = {'data_dir': '/data', 'listen': '127.0.0.1:4793', 'public_url': gateway, 'tls': True,
                   'allowed_origins': ['https://app.vibeface.dev'], 'relay_listen': '127.0.0.1:4792',
                   'relay_url': 'http://127.0.0.1:4792', 'relay_open': True, 'relay_rate': 4 * 1024 * 1024,
                   'relay_max_clients': 128, 'relay_max_clients_per_ip': 8, 'forward_any': True,
                   'forward_sessions': 32, 'forward_queue': 192, 'forward_rate': 262144, 'forward_per_ip': 8,
                   'mesh_network': 'deploy-fixture'}
        result = json.loads(docker('run', '--rm', '-i', *base, '--entrypoint',
                                  '/opt/vibeface/vibeface-core', identity, '--control',
                                  input=json.dumps({'command': 'init', 'options': options})))
        release_format.require(result.get('ok') is True, 'isolated Core fixture initialization failed')
        # Like the host's root-owned TLS directory: root writes the pair, the Node only reads it.
        docker('run', '--rm', *base, '-v', tls + ':/tls', '--entrypoint', 'python3', identity, '-c',
               "from pathlib import Path; import os, shutil; p=Path('/data'); os.chmod(p,0o700); (p/'node.lock').touch(); "
               "[os.chown(x,1001,1001) for x in [p,*p.rglob('*')]]; "
               "[(shutil.copyfile(p/n,'/tls/'+n), os.chown('/tls/'+n,0,1001), os.chmod('/tls/'+n,m)) "
               "for n,m in (('tls-cert.pem',0o644),('tls-key.pem',0o640))]")
        for name in ('tls-cert.pem', 'tls-key.pem'):
            base += ['--mount', f'type=volume,src={tls},dst=/data/{name},volume-subpath={name},readonly']
        result = json.loads(docker('run', '--rm', '-i', *base, '--user', '1001:1001', '--entrypoint',
                                  '/opt/vibeface/vibeface-core', identity, '--control',
                                  input='{"command":"inspect","data_dir":"/data"}'))
        release_format.require(isinstance(result, dict) and result.get('ok') is True
                        and isinstance(result.get('result'), dict),
                        'isolated Core inspection failed')
        inspected = result['result']
        release_format.require(set(inspected) == {'status', 'device_id', 'data_dir', 'maintenance_socket',
                        'listen', 'local_listen', 'public_url', 'web_enabled', 'http_enabled',
                        'version', 'write_state', 'mesh', 'peers', 'core_version', 'error'}
                        and inspected['data_dir'] == '/data'
                        and inspected['status'] == 'stopped'
                        and isinstance(inspected['device_id'], str)
                        and len(inspected['device_id']) == 64
                        and all(char in '0123456789abcdef' for char in inspected['device_id']),
                        'isolated Core inspection did not identify the stopped fixture')
        device = inspected['device_id']
        environment = ['-e', 'VIBEFACE_ROLE=node', '-e', 'VIBEFACE_LISTEN=127.0.0.1:4793',
                       '-e', 'VIBEFACE_EXPECTED_VERSION=' + info['version'],
                       '-e', 'VIBEFACE_EXPECTED_SOURCE=' + info['source_sha'],
                       '-e', 'VIBEFACE_EXPECTED_DEVICE=' + device]
        # The image pins the official issuer, so the fixture Node runs only under its own anchor.
        refused = subprocess.run(['docker', 'run', '--rm', *base, '--user', '1001:1001', *environment,
                                  identity, 'guard'], capture_output=True, timeout=60)
        release_format.require(refused.returncode != 0, 'the guard accepted a Node other than the pinned issuer')
        anchor = output / 'fixture-bootstrap.json'
        anchor.write_text(json.dumps({'issuer': device, 'udp_host': '127.0.0.1', 'udp_port': 4793,
                                      'gateway_url': gateway}))
        base += ['-v', f'{anchor}:/opt/vibeface/public-bootstrap.json:ro']
        container = docker('run', '-d', *base, '--init', '--read-only', '--user', '1001:1001',
                           '--cap-drop', 'ALL', '--security-opt', 'no-new-privileges:true',
                           '--tmpfs', '/tmp:rw,nosuid,noexec,size=64m,mode=1777', *environment, identity).strip()
        for _ in range(30):
            health = subprocess.run(['docker', 'exec', container, 'python3', '/opt/vibeface/runtime.py', 'health'],
                                    capture_output=True, text=True)
            if health.returncode == 0:
                break
            time.sleep(1)
        release_format.require(health.returncode == 0 and json.loads(health.stdout)['device_id'] == device,
                        'Core fixture health or identity mismatch')
        docker('stop', '--time', '30', container)
        state = json.loads(docker('inspect', container))[0]['State']
        release_format.require(state['ExitCode'] == 0 and not state['OOMKilled'], 'Core did not stop gracefully')
        docker('start', container)
        for _ in range(30):
            health = subprocess.run(['docker', 'exec', container, 'python3', '/opt/vibeface/runtime.py', 'health'],
                                    capture_output=True, text=True)
            if health.returncode == 0:
                break
            time.sleep(1)
        release_format.require(health.returncode == 0 and json.loads(health.stdout)['device_id'] == device,
                        'Core identity changed after restart')
    finally:
        if container:
            docker('rm', '-f', container)
        docker('volume', 'rm', volume, tls)


def static_smoke(identity, component, role, sha):
    container = subprocess.check_output(['docker', 'run', '-d', '--platform', 'linux/amd64', '--init', '--read-only',
                                         '--cap-drop', 'ALL', '--security-opt', 'no-new-privileges:true',
                                         '--tmpfs', '/tmp:rw,nosuid,noexec,size=64m,mode=1777', '-p', '127.0.0.1::8080', identity], text=True).strip()
    try:
        binding = subprocess.check_output(['docker', 'port', container, '8080/tcp'], text=True).strip()
        release_format.require(re.fullmatch(r'127\.0\.0\.1:[0-9]+', binding), 'invalid smoke binding')
        origin = 'http://' + binding
        directory = component / ('web' if role == 'app' else 'site')
        for _ in range(30):
            try:
                with urllib.request.urlopen(origin + '/', timeout=2) as response:
                    html = response.read()
                    release_format.require(response.headers.get('X-Vibeface-Source') == sha, 'static image source mismatch')
                break
            except (OSError, urllib.error.URLError):
                time.sleep(1)
        else:
            raise ValueError('static image did not become ready')
        expected = directory / ('_shell.html' if role == 'app' else 'index.html')
        release_format.require(html == expected.read_bytes(), 'static image entry differs from released bytes')
        if role == 'app':
            with urllib.request.urlopen(origin + '/connect', timeout=5) as response:
                release_format.require(response.read() == expected.read_bytes(), 'App SPA fallback changed')
        for path in ('/api/missing', '/assets/not-a-release-asset.js'):
            try:
                urllib.request.urlopen(origin + path, timeout=5)
            except urllib.error.HTTPError as error:
                release_format.require(error.code == 404, 'unexpected static error response')
            else:
                raise ValueError('static image serves a missing API or asset')
    finally:
        checked(['docker', 'rm', '-f', container], stdout=subprocess.DEVNULL)


def transport(environment):
    host, user = environment['DEPLOY_HOST'], environment['DEPLOY_USER']
    port = environment.get('DEPLOY_PORT') or '22'
    release_format.require(re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9.-]*', host)
                    and re.fullmatch(r'[a-z_][a-z0-9_-]*', user)
                    and port.isdecimal() and 1 <= int(port) <= 65535, 'invalid SSH destination')
    for key in ('DEPLOY_SSH_KEY', 'DEPLOY_KNOWN_HOSTS', 'DEPLOY_CONFIG'):
        release_format.require(environment.get(key), 'missing deployment configuration: ' + key)
    return host, user, port


@contextmanager
def deployment_connection(service, directory):
    host, user, port = transport(os.environ)
    config = json.loads(os.environ['DEPLOY_CONFIG'])
    release_format.require(config['role'] == service, 'environment role does not match selected service')
    with tempfile.TemporaryDirectory(dir=directory, prefix='ssh-') as temporary:
        temporary = Path(temporary)
        os.chmod(temporary, 0o700)
        key = temporary / 'key'; known = temporary / 'known_hosts'; settings = temporary / 'config.json'
        for path, content in ((key, os.environ['DEPLOY_SSH_KEY']),
                              (known, os.environ['DEPLOY_KNOWN_HOSTS']),
                              (settings, json.dumps(config))):
            path.write_text(content + '\n'); os.chmod(path, 0o600)
        host_key = host if port == '22' else f'[{host}]:{port}'
        checked(['ssh-keygen', '-F', host_key, '-f', str(known)], stdout=subprocess.DEVNULL)
        options = ['-i', str(key), '-o', 'BatchMode=yes', '-o', 'StrictHostKeyChecking=yes',
                   '-o', f'UserKnownHostsFile={known}', '-o', 'ConnectTimeout=15',
                   '-o', 'ServerAliveInterval=15', '-o', 'ServerAliveCountMax=3']
        remote = f'{user}@{host}'
        ssh = ['ssh', '-T', *options, '-p', port, remote]
        yield config, settings, ssh, ['scp', *options, '-P', port], remote, user


def deployment_shell(user, command):
    return ('exec ' if user == 'root' else 'exec sudo -n ') + shlex.join(command)


def validate_origin(origin):
    release_format.require(isinstance(origin, dict), 'invalid Node rehearsal origin')
    if origin == {'mode': 'first_install'}:
        return origin
    release_format.require(set(origin) == {'mode', 'tag', 'source_sha'} and origin['mode'] == 'upgrade'
                           and re.fullmatch(r'[0-9a-f]{40}', origin['source_sha'])
                           and isinstance(origin['tag'], str)
                           and re.fullmatch(r'core-v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-rc\.[1-9][0-9]*|-hourly\.(?:[0-9]{14}|[0-9]{10}))?',
                                            origin['tag']), 'invalid Node rehearsal origin')
    return origin


def capture_node_origin(destination):
    destination = Path(destination).absolute()
    destination.parent.mkdir(parents=True, exist_ok=True)
    with deployment_connection('node', destination.parent) as (config, _, ssh, _, _, user):
        script = (ROOT / 'scripts/deploy-activate.py').read_text()
        command = deployment_shell(user, ['python3', '-I', '-B', '-c', script, '--config', '-', '--node-origin'])
        try:
            response = subprocess.check_output([*ssh, command], input=json.dumps(config), text=True, timeout=90)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
            raise ValueError('could not confirm the configured Node rehearsal predecessor') from error
        origin = validate_origin(json.loads(response))
    with destination.open('x') as file:
        json.dump(origin, file)
    return origin


def live_node_schema(config, ssh, user):
    """Read the live Node database definitions read-only over the deployment connection."""
    script = (ROOT / 'scripts/deploy-activate.py').read_text()
    command = deployment_shell(user, ['python3', '-I', '-B', '-c', script, '--config', '-', '--node-schema'])
    try:
        response = subprocess.check_output([*ssh, command], input=json.dumps(config), text=True, timeout=90)
        return schema_additive.from_master(json.loads(response))
    except (subprocess.CalledProcessError, subprocess.TimeoutExpired, json.JSONDecodeError) as error:
        raise ValueError('could not read the live Node database schema') from error


def production_schema_preflight(origin, info, config, ssh, user):
    """Refuse before any host change when the live Node database lacks the candidate's additive schema."""
    candidate = candidate_schema(origin['source_sha'], info['source_sha'])
    if candidate is None:
        print('Node schema preflight skipped: DATA_EPOCH changed', file=sys.stderr, flush=True)
        return
    live = live_node_schema(config, ssh, user)
    return reviewed_tables(origin, info, live, candidate, os.environ.get('NODE_SCHEMA_APPROVAL', ''))


def reviewed_tables(origin, info, live, candidate, approval):
    try:
        statements, summary = schema_additive.repair(live, *candidate)
    except schema_additive.NotAdditive as error:
        raise ValueError('Node schema preflight refused: the candidate Core schema is not an additive upgrade '
                         f'of the live Node database and needs a DATA_EPOCH bump: {error}') from None
    if statements:
        activation = runpy.run_path(str(ROOT / 'scripts/deploy-activate.py'))
        digest = activation['schema_digest']([origin['source_sha'], info['source_sha'], statements])
        if not approval:
            raise ValueError(
                f'Node schema preflight refused ({schema_additive.describe(summary)}): nothing on the host was changed. '
                'Only new tables and their indexes can be approved for offline activation. '
                f'Review the release pair and DDL before using --schema-approval {digest}:\n' + '\n'.join(statements))
        release_format.require(approval == digest, 'schema approval does not match the release pair and DDL')
        with closing(schema_additive.load(live)) as db:
            plan = activation['table_plan'](schema_additive.master_sql(db), statements)
        return dict(plan, approval=digest)
    release_format.require(not approval, 'schema approval supplied but no tables need repair')
    print('Node schema preflight up_to_date', file=sys.stderr, flush=True)


def confirmed_rehearsal(output, info):
    receipt = json.loads((output / 'rehearsal-target.json').read_text())
    release_format.require(receipt['tag'] == info['tag'] and receipt['source_sha'] == info['source_sha'],
                           'Node rehearsal does not match the prepared candidate')
    release_format.require(receipt.get('schema_approval', '') == os.environ.get('NODE_SCHEMA_APPROVAL', ''),
                           'Node schema approval differs from the rehearsal')
    return validate_origin(receipt['origin'])


def activate(service, output):
    output = Path(output).resolve()
    info = json.loads((output / 'deployment.json').read_text())
    release_format.require(service in info['targets'], 'image was not prepared for this service')
    component = 'www' if service == 'www' else 'app' if service == 'app' else 'core'
    identity = info['images'][component]
    release_format.require(re.fullmatch(r'sha256:[0-9a-f]{64}', identity), 'invalid prepared image ID')
    archive = output / f'{component}.image.tar.gz'
    activation = runpy.run_path(str(ROOT / 'scripts/deploy-activate.py'))
    timing = activation['activation_timing']
    with timing('runner_archive_verify'):
        accepted_images = activation['archive_images'](archive, identity)
    origin = confirmed_rehearsal(output, info) if service == 'node' else None
    with deployment_connection(service, output) as (config, settings, ssh, scp, remote, user):
        schema_plan = None
        if origin is not None and origin['mode'] == 'upgrade' and origin['tag'] != info['tag']:
            # Read-only, before staging, the maintenance lease or any stop on the host.
            with timing('runner_schema_preflight'):
                schema_plan = production_schema_preflight(origin, info, config, ssh, user)
        release_format.require(not os.environ.get('NODE_SCHEMA_APPROVAL') or schema_plan,
                               'schema approval requires a matching Node upgrade')
        with timing('runner_stage'):
            stage = subprocess.check_output(
                [*ssh, 'umask 077; mktemp -d /tmp/vibeface-deploy.XXXXXXXX'], text=True).strip()
            release_format.require(re.fullmatch(r'/tmp/vibeface-deploy\.[a-zA-Z0-9]+', stage),
                                   'invalid remote staging directory')
        cleanup_stage = True
        try:
            with timing('runner_transfer'):
                with suppress(OSError, ValueError):
                    os.write(sys.stderr.fileno(),
                             f'deploy-transfer archive_bytes={archive.stat().st_size}\n'.encode('ascii'))
                with timing('runner_transfer_archive_bundle'):
                    checked([*scp, str(settings), str(ROOT / 'scripts/deploy-activate.py'),
                             str(archive), f'{remote}:{stage}/'], stdout=subprocess.DEVNULL)
                with timing('runner_transfer_support_tree'):
                    checked([*scp, '-r', str(ROOT / 'deploy'), f'{remote}:{stage}/'],
                            stdout=subprocess.DEVNULL)
            with timing('runner_archive_digest'):
                archive_digest = release_archive.digest(archive)
            command = ['python3', stage + '/deploy-activate.py', '--config', stage + '/config.json',
                       '--image', identity, '--tag', info['tag'], '--source-sha', info['source_sha'],
                       '--version', info['version'], '--archive', stage + f'/{component}.image.tar.gz',
                       '--archive-sha256', archive_digest]
            if origin is not None:
                command += ['--rehearsed-from', json.dumps(origin)]
            if schema_plan:
                command += ['--schema-plan', json.dumps(schema_plan)]
            # A dropped SSH connection leaves activation state for reconciliation, never an automatic retry.
            shell = deployment_shell(user, command)
            with timing('runner_activation'):
                receipt = json.loads(subprocess.check_output([*ssh, shell], text=True))
                release_format.require(receipt.get('status') in ('activated', 'already_active')
                                and receipt.get('image') in accepted_images
                                and receipt.get('source_sha') == info['source_sha']
                                and receipt.get('version') == info['version'], 'invalid remote activation receipt')
        except subprocess.CalledProcessError as error:
            # SSH status 255 means the remote outcome is unknown; retain the stage for
            # reconciliation. Known command failures have completed and can be cleaned.
            cleanup_stage = error.returncode != 255
            raise
        finally:
            if cleanup_stage:
                subprocess.run([*ssh, 'rm -rf -- ' + shlex.quote(stage)],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return {'service': service, 'tag': info['tag'], 'source_sha': info['source_sha'],
            'image': receipt['image'], 'prepared_image': identity}


def rehearsal_schema_mismatch(image, data, candidate_config, host, project, schema_plan=None):
    name = project + '-schema-precheck'
    try:
        with tempfile.TemporaryDirectory(dir=host, prefix='schema-precheck-') as directory:
            snapshot = Path(directory)
            for file in ('identity.json', 'bootstrap.json', 'data-epoch.json', 'tls-cert.pem', 'tls-key.pem'):
                shutil.copy2(data / file, snapshot / file)
            shutil.copy2(candidate_config, snapshot / 'config.json')
            deadline = time.monotonic() + 5

            def check_deadline(*_):
                if time.monotonic() >= deadline:
                    raise TimeoutError('fixture snapshot timed out')

            src = (data / 'node.sqlite3').as_uri() + '?mode=ro'
            with closing(sqlite3.connect(src, uri=True, timeout=3)) as source, \
                    closing(sqlite3.connect(snapshot / 'node.sqlite3', timeout=3)) as target:
                source.backup(target, pages=32, progress=check_deadline, sleep=0.1)
            if schema_plan:
                schema_additive.apply(snapshot / 'node.sqlite3', schema_plan['statements'])
            try:
                result = subprocess.run(
                    ['docker', 'run', '--rm', '-i', '--network', 'none', '--read-only', '--name', name,
                     '--log-driver', 'none', '--pull', 'never', '--tmpfs', '/tmp:rw,nosuid,noexec,mode=1777', '-v', f'{snapshot}:/data',
                     '--entrypoint', '/opt/vibeface/vibeface-core', image, '--control'],
                    input=json.dumps({'command': 'access', 'data_dir': '/data', 'json': True}),
                    capture_output=True, text=True, timeout=10)
            except subprocess.TimeoutExpired:
                with suppress(OSError, subprocess.TimeoutExpired):
                    subprocess.run(['docker', 'rm', '-f', name], stdout=subprocess.DEVNULL,
                                   stderr=subprocess.DEVNULL, timeout=10)
                return False
            if result.returncode:
                return False
            reply = json.loads(result.stdout)
    except (OSError, sqlite3.Error, ValueError):
        return False
    return (isinstance(reply, dict) and reply.get('ok') is False
            and isinstance(reply.get('error'), str) and reply['error'].startswith('data_schema_mismatch: '))


def pinned_source(sha, path):
    release_format.require(re.fullmatch(r'[0-9a-f]{40}', sha), 'invalid Node source commit')
    # The runner checkout is shallow and owned by another user, so read pinned sources from GitHub.
    return deploy.gh('api', '-H', 'Accept: application/vnd.github.raw+json',
                     f'repos/{deploy.REPOSITORY}/contents/{path}?ref={sha}')


def candidate_schema(predecessor, candidate):
    """Return the candidate schema and derived objects, or None when a DATA_EPOCH change rebuilds the data."""
    if (schema_additive.data_epoch(pinned_source(predecessor, schema_additive.EPOCH))
            != schema_additive.data_epoch(pinned_source(candidate, schema_additive.EPOCH))):
        return None
    return (pinned_source(candidate, schema_additive.SCHEMA),
            schema_additive.derived_objects(pinned_source(candidate, schema_additive.GUARD)))


def additive_schema_repair(predecessor, candidate, database):
    """Repair the fixture while the old Core runs, as operators repair existing Nodes before an additive upgrade."""
    target = candidate_schema(predecessor, candidate)
    if target is None:
        print('Node rehearsal additive_schema_repair skipped: DATA_EPOCH changed', file=sys.stderr, flush=True)
        return []
    try:
        statements, summary = schema_additive.repair(pinned_source(predecessor, schema_additive.SCHEMA), *target)
    except schema_additive.NotAdditive as error:
        raise ValueError('rehearsal candidate_upgrade refused: the Core schema change is not additive '
                         f'and needs a DATA_EPOCH bump: {error}') from None
    if statements:
        schema_additive.apply(database, statements)
    print(f'Node rehearsal additive_schema_repair {schema_additive.describe(summary)}', file=sys.stderr, flush=True)
    return statements


def rehearse(output, *, origin_path=None):
    """Rehearse a verified origin for apply, or the prior publication for validation."""
    release_format.require(os.geteuid() == 0 and sys.platform == 'linux',
                    'the activation rehearsal requires root on a disposable Linux runner')
    output = Path(output).resolve()
    info = json.loads((output / 'deployment.json').read_text())
    origin = validate_origin(json.loads(Path(origin_path).read_text())) if origin_path is not None else None
    if origin is None:
        previous = deploy.previous(info['tag'])
    else:
        previous = origin if origin['mode'] == 'upgrade' else None
    already_current = bool(origin and previous and previous['tag'] == info['tag'])
    if os.environ.get('NODE_SCHEMA_APPROVAL'):
        release_format.require(origin and previous and not already_current, 'schema approval requires an upgrade')
        release_format.parse_tag(previous['tag'])
    if previous and not already_current:
        try:
            release_format.parse_tag(previous['tag'])
        except ValueError:
            # Predecessor on host uses a legacy tag format; rehearse candidate_first_boot + idempotent_verify
            # while still recording the real origin for schema preflight and --rehearsed-from checks.
            previous = None
    if previous:
        # The rehearsal starts this predecessor directly from the local Docker store.
        previous = info if already_current else build('node', previous['tag'], output / 'previous', export_archive=False)
        if origin:
            release_format.require(previous['source_sha'] == origin['source_sha'],
                                   'deployed Node source differs from the predecessor release')
    seed = previous or info
    host = Path(tempfile.mkdtemp(dir=output, prefix='rehearsal-'))
    data, tls = host / 'state', host / 'tls'
    public_url = 'https://127.0.0.1:4792'
    options = {'data_dir': '/data', 'listen': '0.0.0.0:4792', 'public_url': public_url, 'tls': True,
               'allowed_origins': ['https://app.vibeface.dev'], 'relay_listen': '0.0.0.0:3340',
               'relay_url': 'http://127.0.0.1:3340', 'relay_open': True, 'relay_rate': 4 * 1024 * 1024,
               'relay_max_clients': 128, 'relay_max_clients_per_ip': 8, 'forward_any': True,
               'forward_sessions': 32, 'forward_queue': 192, 'forward_rate': 262144, 'forward_per_ip': 8,
               'mesh_network': 'deploy-fixture'}
    project = 'vibeface-rehearsal-' + uuid.uuid4().hex[:24]
    fixtures, receipts = {}, []

    def initialize(identity, directory):
        directory.mkdir()
        result = json.loads(subprocess.check_output(
            ['docker', 'run', '--rm', '-i', '--network', 'none', '-v', f'{directory}:/data', '--entrypoint',
             '/opt/vibeface/vibeface-core', identity, '--control'],
            input=json.dumps({'command': 'init', 'options': options}), text=True))
        release_format.require(result.get('ok') is True, 'fixture Node initialization failed')
        return result['result']['device_id']

    def state():
        connection = sqlite3.connect((data / 'node.sqlite3').as_uri() + '?mode=ro', uri=True)
        try:
            bootstrap = connection.execute("SELECT value FROM identity_meta WHERE key='bootstrap_capability_hash'").fetchone()
            release_format.require(bootstrap is not None, 'fixture bootstrap database record is missing')
        finally:
            connection.close()
        return ([release_archive.digest(data / name) for name in ('identity.json', 'bootstrap.json', 'data-epoch.json')], bootstrap)

    def activate_fixture(released, expected, phase, schema_plan=None):
        start = time.monotonic()
        identity = released['images']['core']
        if identity not in fixtures:
            container = subprocess.check_output(['docker', 'create', identity], text=True).strip()
            try:
                checked(['docker', 'cp', str(anchor), container + ':/opt/vibeface/public-bootstrap.json'])
                fixtures[identity] = subprocess.check_output(['docker', 'commit', container], text=True).strip()
            finally:
                checked(['docker', 'rm', container], stdout=subprocess.DEVNULL)
        fixture = fixtures[identity]
        extra = ['--rehearsed-from', json.dumps(origin), '--schema-plan', json.dumps(schema_plan)] if schema_plan else []
        result = subprocess.run([sys.executable, '-B', str(ROOT / 'scripts/deploy-activate.py'), '--config', '-',
                                 '--image', fixture, '--tag', released['tag'], '--source-sha', released['source_sha'],
                                 '--version', released['version'], *extra],
                                input=json.dumps(config), capture_output=True, text=True)
        release_format.require(result.returncode == 0, f'rehearsal {phase} failed: ' + (result.stderr.strip() or 'activation failed'))
        receipt = json.loads(result.stdout)
        release_format.require(receipt['status'] == expected and receipt['image'] == fixture
                        and receipt['source_sha'] == released['source_sha'] and receipt['version'] == released['version'],
                        'rehearsal receipt differs')
        release_format.require(state() == preserved, 'rehearsal changed the existing Node identity or data')
        receipts.append(receipt['status'])
        print(f'Node rehearsal {phase} passed in {time.monotonic() - start:.3f}s', file=sys.stderr, flush=True)

    try:
        # Initialize with the old binary; only its fixture anchor differs from published bytes.
        device = initialize(seed['images']['core'], data)
        preserved = state()
        (data / 'node.lock').touch()
        checked(['chown', '-R', '1001:1001', str(data)])
        if os.environ.get('NODE_SCHEMA_APPROVAL'):
            # The fixture Node account must traverse the root-owned rehearsal directory.
            os.chown(host, 0, 1001)
            os.chmod(host, 0o710)
        os.chmod(data, 0o700)
        checked(['install', '-d', '-o', 'root', '-g', '1001', '-m', '0750', str(tls)])
        checked(['install', '-o', 'root', '-g', 'root', '-m', '0644', str(data / 'tls-cert.pem'), str(tls / 'tls-cert.pem')])
        checked(['install', '-o', 'root', '-g', '1001', '-m', '0640', str(data / 'tls-key.pem'), str(tls / 'tls-key.pem')])
        anchor = host / 'public-bootstrap.json'
        anchor.write_text(json.dumps({'issuer': device, 'udp_host': '127.0.0.1', 'udp_port': 4792,
                                      'gateway_url': public_url}))
        config = {'project': project, 'role': 'node', 'deploy_dir': str(host / 'deploy'),
                  'listen': '0.0.0.0:4792', 'data_dir': str(data), 'tls_dir': str(tls), 'device_id': device,
                  'uid': 1001, 'gid': 1001, 'public_url': public_url}
        activate_fixture(seed, 'activated', 'predecessor_boot' if previous else 'candidate_first_boot')
        if previous and not already_current:
            schema_plan = None
            approval = os.environ.get('NODE_SCHEMA_APPROVAL')
            if approval:
                target_schema = candidate_schema(previous['source_sha'], info['source_sha'])
                release_format.require(origin and target_schema, 'schema approval requires a same-epoch upgrade')
                with closing(sqlite3.connect((data / 'node.sqlite3').as_uri() + '?mode=ro', uri=True)) as db:
                    live = schema_additive.from_master(schema_additive.master_sql(db))
                schema_plan = reviewed_tables(origin, info, live, target_schema, approval)
            elif additive_schema_repair(previous['source_sha'], info['source_sha'], data / 'node.sqlite3'):
                checked(['chown', '-R', '1001:1001', str(data)])
            # Reproduce a host whose running old Core now sees the candidate's complete config format.
            candidate = host / 'candidate-state'
            initialize(info['images']['core'], candidate)
            if rehearsal_schema_mismatch(info['images']['core'], data, candidate / 'config.json', host, project, schema_plan):
                raise ValueError('rehearsal candidate_upgrade refused: data_schema_mismatch')
            replacement = data / '.config.rehearsal.json'
            shutil.copy2(candidate / 'config.json', replacement)
            os.chown(replacement, 1001, 1001)
            os.replace(replacement, data / 'config.json')
            activate_fixture(info, 'activated', 'candidate_upgrade', schema_plan)
        activate_fixture(info, 'already_active', 'idempotent_verify')
    finally:
        checked(['docker', 'compose', '--project-name', project, '-f', str(ROOT / 'deploy/compose.yaml'), 'down'],
                env=dict(os.environ, VIBEFACE_IMAGE=seed['images']['core']),
                stdout=subprocess.DEVNULL)
        if fixtures:
            subprocess.run(['docker', 'image', 'rm', *fixtures.values()],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if origin is not None:
        with (output / 'rehearsal-target.json').open('x') as receipt:
            json.dump({'tag': info['tag'], 'source_sha': info['source_sha'], 'origin': origin,
                       'schema_approval': os.environ.get('NODE_SCHEMA_APPROVAL', '')}, receipt)
    return {'service': 'node', 'tag': info['tag'], 'previous_tag': previous['tag'] if previous else None,
            'mode': 'already_current' if already_current else 'upgrade' if previous else 'first_release', 'rehearsal': receipts,
            'identity_and_data_preserved': True}


def self_test():
    base = {'DEPLOY_HOST': 'host.example', 'DEPLOY_USER': 'deploy', 'DEPLOY_SSH_KEY': 'fixture',
            'DEPLOY_KNOWN_HOSTS': 'fixture', 'DEPLOY_CONFIG': '{}'}
    assert transport(base) == ('host.example', 'deploy', '22')
    for key, value in (('DEPLOY_HOST', '-oProxyCommand=bad'), ('DEPLOY_USER', 'x;id'),
                       ('DEPLOY_PORT', '0'), ('DEPLOY_PORT', '65536'), ('DEPLOY_SSH_KEY', '')):
        with TestCase().assertRaises(ValueError, msg='accepted invalid transport'):
            transport(dict(base, **{key: value}))
    from unittest.mock import patch
    origin = {'mode': 'upgrade', 'tag': 'core-v0.0.1-hourly.20261201150000', 'source_sha': 'a' * 40}
    legacy_origin = {'mode': 'upgrade', 'tag': 'core-v0.0.1-hourly.2026120115', 'source_sha': 'a' * 40}
    assert validate_origin(legacy_origin) == legacy_origin
    with TestCase().assertRaisesRegex(ValueError, 'invalid Node rehearsal origin'):
        validate_origin({'mode': 'upgrade', 'tag': 'core-v0.0.1-..', 'source_sha': 'a' * 40})
    with tempfile.TemporaryDirectory() as temporary:
        target = Path(temporary) / 'origin.json'
        environment = dict(base, DEPLOY_CONFIG=json.dumps({'role': 'node'}))
        with patch.dict(os.environ, environment), patch(__name__ + '.checked') as known, \
                patch('subprocess.check_output', return_value=json.dumps(origin)) as query:
            assert capture_node_origin(target) == json.loads(target.read_text()) == origin
            known.assert_called_once()
            args, kwargs = query.call_args
            assert '-T' in args[0] and 'StrictHostKeyChecking=yes' in args[0]
            command = shlex.split(args[0][-1])
            assert command[:6] == ['exec', 'sudo', '-n', 'python3', '-I', '-B']
            assert command[-3:] == ['--config', '-', '--node-origin']
            compile(command[command.index('-c') + 1], 'remote-activator', 'exec')
            assert json.loads(kwargs['input']) == {'role': 'node'} and kwargs['timeout'] == 90
            query.side_effect = subprocess.CalledProcessError(255, ['ssh'])
            with TestCase().assertRaisesRegex(ValueError, 'could not confirm'):
                capture_node_origin(target.with_name('not-acknowledged.json'))
            assert not target.with_name('not-acknowledged.json').exists()
    import hashlib
    import io
    import tarfile
    config_blob = json.dumps({'architecture': 'amd64', 'os': 'linux', 'rootfs': {'type': 'layers', 'diff_ids': []}}).encode()
    prepared_image = 'sha256:' + hashlib.sha256(config_blob).hexdigest()
    manifest_type = 'application/vnd.oci.image.manifest.v1+json'
    manifest_blob = json.dumps({'schemaVersion': 2, 'mediaType': manifest_type,
                               'config': {'digest': prepared_image}, 'layers': []}).encode()
    manifest_image = 'sha256:' + hashlib.sha256(manifest_blob).hexdigest()
    for service, component in (('node', 'core'), ('app', 'app'), ('www', 'www')):
        for status, returned_image, dropped in (
                ('activated', prepared_image, False), ('already_active', prepared_image, False),
                ('activated', manifest_image, False), ('already_active', manifest_image, False),
                ('activated', 'sha256:' + 'b' * 64, False), ('already_active', 'sha256:' + 'b' * 64, False),
                ('activated', prepared_image, True), ('scp_bundle_1', prepared_image, False),
                ('scp_support_255', prepared_image, False)):
            with tempfile.TemporaryDirectory() as temporary:
                output = Path(temporary)
                info = {'targets': [service], 'tag': f'{component}-v0.0.1', 'version': '0.0.1',
                        'source_sha': 'c' * 40, 'images': {component: prepared_image}}
                (output / 'deployment.json').write_text(json.dumps(info))
                if service == 'node':
                    with TestCase().assertRaises(FileNotFoundError):
                        confirmed_rehearsal(output, info)
                    (output / 'rehearsal-target.json').write_text(json.dumps(
                        {'tag': info['tag'], 'source_sha': info['source_sha'], 'origin': {'mode': 'first_install'}}))
                entries = {'manifest.json': json.dumps([{'Config': 'blobs/sha256/' + prepared_image[7:], 'RepoTags': None, 'Layers': []}]).encode(),
                           'index.json': json.dumps({'schemaVersion': 2, 'manifests': [
                               {'mediaType': manifest_type, 'digest': manifest_image, 'size': len(manifest_blob)}]}).encode(),
                           'blobs/sha256/' + prepared_image[7:]: config_blob,
                           'blobs/sha256/' + manifest_image[7:]: manifest_blob}
                with tarfile.open(output / f'{component}.image.tar.gz', 'w:gz') as bundle:
                    for name, content in entries.items():
                        member = tarfile.TarInfo(name); member.size = len(content)
                        bundle.addfile(member, io.BytesIO(content))
                stage = '/tmp/vibeface-deploy.Fixture'
                calls = []
                def transfer(args, **kwargs):
                    assert args[0] in ('ssh-keygen', 'scp'), args
                    if args[0] == 'scp':
                        assert args[-1] == f'root@host.example:{stage}/'
                    calls.append(args)
                    if args[0] == 'scp' and ((status == 'scp_bundle_1' and '-r' not in args)
                                            or (status == 'scp_support_255' and '-r' in args)):
                        raise subprocess.CalledProcessError(1 if status == 'scp_bundle_1' else 255, args)
                def response(args, **kwargs):
                    assert args[0] == 'ssh', args
                    calls.append(args)
                    if args[-1] == 'umask 077; mktemp -d /tmp/vibeface-deploy.XXXXXXXX':
                        return stage + '\n'
                    assert f'{stage}/deploy-activate.py' in args[-1], args
                    assert f'--image {prepared_image}' in args[-1]
                    command = shlex.split(args[-1])
                    assert ('--rehearsed-from' in command) == (service == 'node')
                    if service == 'node':
                        assert json.loads(command[command.index('--rehearsed-from') + 1]) == {'mode': 'first_install'}
                    if dropped:
                        raise subprocess.CalledProcessError(255, args)
                    return json.dumps({'status': status, 'image': returned_image,
                                       'source_sha': info['source_sha'], 'version': info['version']})
                def cleanup(args, **kwargs):
                    assert args[0] == 'ssh' and args[-1] == f'rm -rf -- {stage}', args
                    calls.append(args)
                    return subprocess.CompletedProcess(args, 0)
                environment = dict(base, DEPLOY_USER='root', DEPLOY_CONFIG=json.dumps({'role': service}))
                with patch('os.write') as phases, patch.dict(os.environ, environment), \
                     patch(__name__ + '.checked', side_effect=transfer), \
                     patch('subprocess.check_output', side_effect=response), patch('subprocess.run', side_effect=cleanup):
                    if status.startswith('scp_'):
                        with TestCase().assertRaises(subprocess.CalledProcessError) as caught:
                            activate(service, output)
                        assert caught.exception.returncode == int(status.rsplit('_', 1)[1])
                    elif dropped:
                        with TestCase().assertRaises(subprocess.CalledProcessError) as caught:
                            activate(service, output)
                        assert caught.exception.returncode == 255
                    elif returned_image == 'sha256:' + 'b' * 64:
                        with TestCase().assertRaisesRegex(ValueError, 'invalid remote activation receipt'):
                            activate(service, output)
                    else:
                        assert activate(service, output) == {'service': service, 'tag': info['tag'],
                            'source_sha': 'c' * 40, 'image': returned_image, 'prepared_image': prepared_image}
                expected = ['runner_archive_verify', 'runner_stage',
                            'runner_transfer_archive_bundle', 'runner_transfer_support_tree', 'runner_transfer',
                            'runner_archive_digest', 'runner_activation']
                outcome = 'error' if dropped or returned_image == 'sha256:' + 'b' * 64 else 'success'
                assert all(call.args[0] == sys.stderr.fileno() for call in phases.call_args_list)
                lines = [call.args[1].decode('ascii').rstrip('\n') for call in phases.call_args_list]
                assert lines.pop(2) == f"deploy-transfer archive_bytes={(output / f'{component}.image.tar.gz').stat().st_size}"
                states = ['success'] * 6 + [outcome]
                if status.startswith('scp_'):
                    expected = expected[:3] + (expected[3:4] if status == 'scp_support_255' else []) + ['runner_transfer']
                    states = ['success'] * (len(expected) - 2) + ['error', 'error']
                assert len(lines) == len(expected), lines
                for name, state, line in zip(expected, states, lines):
                    assert re.fullmatch(rf'deploy-phase phase={name} outcome={state} seconds=\d+\.\d{{3}}', line), line
                assert sum(args[0] == 'scp' for args in calls) == (1 if status == 'scp_bundle_1' else 2)
                assert sum('deploy-activate.py' in args[-1] for args in calls if args[0] == 'ssh') == (0 if status.startswith('scp_') else 1)
                assert sum(args[-1] == f'rm -rf -- {stage}' for args in calls) == (0 if dropped or status == 'scp_support_255' else 1)
    validate_config = runpy.run_path(str(ROOT / 'scripts/deploy-activate.py'))['validate_config']
    for mode, failure in (('dry-upgrade', None), ('dry-fresh', None), ('deployed-upgrade', None),
                          ('deployed-fresh', None), ('already-current', None),
                          ('deployed-upgrade', 'activation'), ('deployed-upgrade', 'data'),
                          ('deployed-upgrade', 'wrong-source'), ('deployed-upgrade', 'schema'),
                          ('deployed-upgrade', 'probe-unknown'), ('deployed-upgrade', 'probe-timeout')):
        has_previous = mode.endswith('upgrade')
        locked = not mode.startswith('dry-')
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary).resolve()
            host = output / 'host'; host.mkdir()
            current = {'tag': 'core-v0.0.1-hourly.20261108120000', 'version': '0.0.1-hourly.20261108120000',
                       'source_sha': 'a' * 40, 'images': {'core': 'sha256:' + 'a' * 64}}
            old = {'tag': 'core-v0.0.1-hourly.20261107120000', 'version': '0.0.1-hourly.20261107120000',
                   'source_sha': 'b' * 40, 'images': {'core': 'sha256:' + 'b' * 64}}
            (output / 'deployment.json').write_text(json.dumps(current))
            origin_path = None
            if locked:
                origin_path = output / 'origin.json'
                choice = old if has_previous else current
                origin = ({'mode': 'first_install'} if mode == 'deployed-fresh' else
                          {'mode': 'upgrade', 'tag': choice['tag'],
                           'source_sha': 'e' * 40 if failure == 'wrong-source' else choice['source_sha']})
                origin_path.write_text(json.dumps(origin))
            initialized, activated, cleaned, probes, probe_cleanup = [], [], [], [], []
            images = {current['images']['core']: 'sha256:' + 'c' * 64,
                      old['images']['core']: 'sha256:' + 'd' * 64}
            containers = {}
            def response(args, **kwargs):
                if args[:2] == ['docker', 'run']:
                    request = json.loads(kwargs['input'])
                    assert request['command'] == 'init' and request['options']['mesh_network'] == 'deploy-fixture'
                    assert args[args.index('--network') + 1] == 'none'
                    identity = args[-2]
                    initialized.append(identity)
                    assert initialized[0] == (old if has_previous else current)['images']['core'], \
                        'rehearsal initialized the candidate instead of the previous release'
                    data = Path(args[args.index('-v') + 1].removesuffix(':/data'))
                    for name in ('identity.json', 'bootstrap.json', 'data-epoch.json', 'tls-cert.pem', 'tls-key.pem'):
                        (data / name).write_text(identity + ':' + name)
                    (data / 'config.json').write_text(json.dumps({'format': identity}))
                    connection = sqlite3.connect(data / 'node.sqlite3')
                    connection.execute('CREATE TABLE identity_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL)')
                    connection.execute("INSERT INTO identity_meta VALUES('bootstrap_capability_hash','preserved')")
                    connection.commit(); connection.close()
                    return json.dumps({'ok': True, 'result': {'device_id': 'e' * 64}})
                if args[:2] == ['docker', 'create']:
                    container = 'fixture-' + str(len(containers)); containers[container] = args[-1]
                    return container
                if args[:2] == ['docker', 'commit']:
                    return images[containers[args[-1]]]
                raise AssertionError('unexpected fixture command: ' + repr(args))
            def command(args, **kwargs):
                if args[0] == 'install':
                    if '-d' in args:
                        Path(args[-1]).mkdir()
                    else:
                        shutil.copyfile(args[-2], args[-1])
                elif args[:2] == ['docker', 'compose']:
                    assert '-f' in args and args[-1] == 'down'
                    cleaned.append(args[args.index('--project-name') + 1])
                elif args[0] != 'chown' and args[:2] not in (['docker', 'cp'], ['docker', 'rm']):
                    raise AssertionError('unexpected fixture command: ' + repr(args))
            def activation(args, **kwargs):
                if args[:3] == ['docker', 'image', 'rm']:
                    return subprocess.CompletedProcess(args, 0)
                if args[:2] == ['docker', 'run']:
                    assert args[args.index('--network') + 1] == 'none' and '--read-only' in args
                    assert args[args.index('--log-driver') + 1] == 'none'
                    assert args[args.index('--pull') + 1] == 'never'
                    assert json.loads(kwargs['input']) == {'command': 'access', 'data_dir': '/data', 'json': True}
                    snapshot = Path(args[args.index('-v') + 1].removesuffix(':/data'))
                    assert snapshot.parent == host and snapshot != host / 'state'
                    assert json.loads((snapshot / 'config.json').read_text())['format'] == current['images']['core']
                    assert args[-2] == current['images']['core'] and activated == [images[old['images']['core']]]
                    with closing(sqlite3.connect(snapshot / 'node.sqlite3')) as copied:
                        assert copied.execute('SELECT value FROM identity_meta').fetchone() == ('preserved',)
                    probes.append((args[args.index('--name') + 1], snapshot))
                    if failure == 'probe-timeout':
                        raise subprocess.TimeoutExpired(args, kwargs['timeout'])
                    reply = {'ok': False, 'error': 'data_schema_mismatch: fixture'} if failure == 'schema' else (
                        {'ok': False, 'error': 'detail contains data_schema_mismatch: fixture'} if failure == 'probe-unknown'
                        else {'ok': True})
                    return subprocess.CompletedProcess(args, 0, json.dumps(reply), '')
                if args[:3] == ['docker', 'rm', '-f']:
                    name, snapshot = probes[-1]
                    assert args[-1] == name and snapshot.is_dir()
                    probe_cleanup.append(name)
                    return subprocess.CompletedProcess(args, 0)
                assert args[2] == str(ROOT / 'scripts/deploy-activate.py')
                settings = json.loads(kwargs['input'])
                validate_config(settings)
                identity = args[args.index('--image') + 1]
                expected = old if has_previous and not activated else current
                assert identity == images[expected['images']['core']]
                data = Path(settings['data_dir'])
                assert json.loads((data / 'config.json').read_text())['format'] == expected['images']['core']
                assert (data / 'identity.json').read_text() == (old if has_previous else current)['images']['core'] + ':identity.json'
                if failure == 'activation' and activated:
                    return subprocess.CompletedProcess(args, 1, '', 'fixture cross-version activation refused')
                if failure == 'data' and activated:
                    connection = sqlite3.connect(data / 'node.sqlite3')
                    connection.execute("UPDATE identity_meta SET value='lost previous data'")
                    connection.commit(); connection.close()
                status = 'already_active' if activated and activated[-1] == identity else 'activated'
                activated.append(identity)
                return subprocess.CompletedProcess(args, 0, json.dumps({'status': status, 'image': identity,
                    'source_sha': expected['source_sha'], 'version': expected['version']}), '')
            temp = tempfile.mkdtemp
            def tempdir(*args, **kwargs):
                return str(host) if kwargs.get('prefix') == 'rehearsal-' else temp(*args, **kwargs)
            with patch.object(os, 'geteuid', return_value=0), patch.object(sys, 'platform', 'linux'), \
                    patch.object(os, 'chown'), patch.object(tempfile, 'mkdtemp', side_effect=tempdir) as directory, \
                    patch.object(deploy, 'previous', return_value={'tag': old['tag']} if has_previous else None) as lookup, \
                    patch(__name__ + '.build', return_value=old) as previous_build, \
                    patch(__name__ + '.additive_schema_repair', return_value=['repair']) as repaired, \
                    patch(__name__ + '.checked', side_effect=command), \
                    patch('subprocess.check_output', side_effect=response), \
                    patch('subprocess.run', side_effect=activation):
                try:
                    result = rehearse(output, origin_path=origin_path)
                except ValueError as error:
                    expected_error = {'activation': 'rehearsal candidate_upgrade failed: fixture cross-version activation refused',
                                      'data': 'rehearsal changed the existing Node identity or data',
                                      'wrong-source': 'deployed Node source differs from the predecessor release',
                                      'schema': 'rehearsal candidate_upgrade refused: data_schema_mismatch'}
                    assert failure and str(error) == expected_error[failure]
                    assert not (output / 'rehearsal-target.json').exists()
                    if failure == 'schema':
                        assert activated == [images[old['images']['core']]]
                        assert json.loads((host / 'state/config.json').read_text())['format'] == old['images']['core']
                else:
                    assert failure in (None, 'probe-unknown', 'probe-timeout'), 'failed upgrade or lost data was accepted'
                    assert result['mode'] == ('already_current' if mode == 'already-current'
                                              else 'upgrade' if has_previous else 'first_release')
                    assert result['previous_tag'] == (old['tag'] if has_previous else
                                                      current['tag'] if mode == 'already-current' else None)
                    if locked:
                        assert confirmed_rehearsal(output, current) == origin
                    else:
                        assert not (output / 'rehearsal-target.json').exists()
                    assert result['rehearsal'] == (['activated', 'activated', 'already_active'] if has_previous
                                                   else ['activated', 'already_active'])
                    assert result['identity_and_data_preserved'] is True
                if locked:
                    lookup.assert_not_called()
                else:
                    lookup.assert_called_once_with(current['tag'])
                if failure == 'wrong-source':
                    directory.assert_not_called()
                    assert not initialized and not activated and not cleaned
                    continue
                directory.assert_any_call(dir=output, prefix='rehearsal-')
                assert len(probes) == int(has_previous) and all(not path.exists() for _, path in probes)
                assert len(probe_cleanup) == int(failure == 'probe-timeout')
                if has_previous:
                    repaired.assert_called_once_with(old['source_sha'], current['source_sha'], host / 'state/node.sqlite3')
                else:
                    repaired.assert_not_called()
                if has_previous:
                    previous_build.assert_called_once_with('node', old['tag'], output / 'previous',
                                                           export_archive=False)
                    assert initialized == [old['images']['core'], current['images']['core']]
                else:
                    previous_build.assert_not_called()
                    assert initialized == [current['images']['core']]
                assert len(cleaned) == 1, 'fixture containers were not cleaned up'
    # Killing the owned save process must unblock its archive reader on a smoke failure.
    popen = subprocess.Popen
    with tempfile.TemporaryDirectory() as directory:
        saving = popen([sys.executable, '-c', 'import time; time.sleep(5)'], stdout=subprocess.PIPE)
        try:
            with patch.object(subprocess, 'Popen', return_value=saving):
                with TestCase().assertRaisesRegex(ValueError, 'fixture failed'):
                    def fail_smoke():
                        raise ValueError('fixture failed')
                    export_image(Path(directory) / 'pending.tar.gz', 'fixture', smoke=fail_smoke)
            assert saving.returncode is not None and saving.returncode != 0
        finally:
            if saving.poll() is None:
                saving.kill()
                saving.wait()

    with tempfile.TemporaryDirectory() as directory:
        saving = popen([sys.executable, '-c', 'import time; time.sleep(5)'], stdout=subprocess.PIPE)

        def join_pool(*_):
            assert saving.wait(timeout=2) != 0

        try:
            with patch.object(subprocess, 'Popen', return_value=saving), patch(__name__ + '.ThreadPoolExecutor') as executor:
                pool = executor.return_value
                pool.__enter__.return_value.submit.return_value.result.side_effect = KeyboardInterrupt
                pool.__exit__.side_effect = join_pool
                with TestCase().assertRaises(KeyboardInterrupt):
                    export_image(Path(directory) / 'pending.tar.gz', 'fixture', smoke=lambda: None)
        finally:
            if saving.poll() is None:
                saving.kill()
                saving.wait()
    old_schema = 'CREATE TABLE `messages` (`id` text NOT NULL, PRIMARY KEY (`id`));\n'
    guard = 'const DERIVED_TABLES: &[&str] = &[];\nconst DERIVED_INDEXES: &[(&str, &str)] = &[];\n'
    sources = {('a', schema_additive.SCHEMA): old_schema, ('a', schema_additive.GUARD): guard,
               ('b', schema_additive.SCHEMA): old_schema.replace(', PRIMARY', ', `quotes` text NULL, PRIMARY'),
               ('b', schema_additive.GUARD): guard,
               ('c', schema_additive.SCHEMA): old_schema.replace('`id` text', '`id` integer'),
               ('c', schema_additive.GUARD): guard,
               ('d', schema_additive.SCHEMA): old_schema.replace('`id` text', '`id` integer'),
               ('d', schema_additive.GUARD): guard}
    for sha in 'abcd':
        sources[sha, schema_additive.EPOCH] = f'pub const DATA_EPOCH: u32 = {2 if sha == "d" else 1};'

    def source(*args):
        path, sha = args[-1].split('/contents/', 1)[1].split('?ref=')
        return sources[sha[0], path]
    with patch.object(deploy, 'gh', side_effect=source):
        node = {'role': 'node', 'data_dir': '/srv/node'}
        upgrade = {'mode': 'upgrade', 'tag': 'core-v0.0.1-hourly.20261201150000', 'source_sha': 'a' * 40}

        def live(schema):
            with closing(sqlite3.connect(':memory:')) as db:
                db.executescript(schema)
                return json.dumps(schema_additive.master_sql(db))
        for schema, candidate, refusal in (
                (sources['b', schema_additive.SCHEMA], 'b', None),
                (old_schema, 'b', 'ALTER TABLE `messages` ADD COLUMN `quotes` text NULL;'),
                (old_schema, 'c', 'not an additive upgrade .* needs a DATA_EPOCH bump'),
                (old_schema, 'd', None)):
            with patch('subprocess.check_output', return_value=live(schema)) as query:
                run = lambda: production_schema_preflight(upgrade, {'source_sha': candidate * 40}, node,
                                                         ['ssh', 'host'], 'deploy')
                if refusal:
                    with TestCase().assertRaisesRegex(ValueError, 'Node schema preflight refused') as caught:
                        run()
                    assert re.search(refusal, str(caught.exception)), caught.exception
                    assert ('ADD COLUMN' in str(caught.exception)) == (candidate == 'b') and '/srv/node' not in str(caught.exception)
                else:
                    run()
                assert query.call_count == (0 if candidate == 'd' else 1)
                if query.called:
                    args, kwargs = query.call_args
                    command = shlex.split(args[0][-1])
                    assert args[0][:2] == ['ssh', 'host'] and command[:3] == ['exec', 'sudo', '-n']
                    assert command[-3:] == ['--config', '-', '--node-schema']
                    assert json.loads(kwargs['input']) == node and kwargs['timeout'] == 90
        with patch('subprocess.check_output', side_effect=subprocess.CalledProcessError(255, ['ssh'])), \
                TestCase().assertRaisesRegex(ValueError, 'could not read the live Node database schema'):
            production_schema_preflight(upgrade, {'source_sha': 'b' * 40}, node, ['ssh', 'host'], 'deploy')
    additions = old_schema + 'CREATE TABLE extra (id TEXT); CREATE INDEX by_id ON extra (id);'
    candidate = (additions, schema_additive.derived_objects(guard))
    info = {'source_sha': 'b' * 40}
    with TestCase().assertRaisesRegex(ValueError, 'preflight refused') as caught:
        reviewed_tables(upgrade, info, old_schema, candidate, '')
    approval = re.search(r'--schema-approval ([a-f0-9]{64})', str(caught.exception))[1]
    plan = reviewed_tables(upgrade, info, old_schema, candidate, approval)
    assert plan['tables'] == ['extra'] and len(plan['statements']) == 2
    for revision, new_schema in (('c', additions), ('b', additions.replace('extra', 'other'))):
        with TestCase().assertRaisesRegex(ValueError, 'does not match'):
            reviewed_tables(upgrade, {"source_sha": revision * 40}, old_schema, (new_schema, candidate[1]), approval)
    with TestCase().assertRaisesRegex(ValueError, 'no tables'):
        reviewed_tables(upgrade, info, additions, candidate, approval)
    # The production preflight runs before staging; an already current Node skips it.
    for origin_tag, preflight_called in ((upgrade['tag'], False), ('core-v0.0.1-hourly.20261201140000', True)):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory)
            info = {'targets': ['node'], 'tag': upgrade['tag'], 'version': '0.0.1-hourly.20261201150000',
                    'source_sha': 'b' * 40, 'images': {'core': 'sha256:' + 'b' * 64}}
            (output / 'deployment.json').write_text(json.dumps(info))
            activation = runpy.run_path(str(ROOT / 'scripts/deploy-activate.py'))
            environment = dict(base, DEPLOY_CONFIG=json.dumps(node))
            with patch.dict(os.environ, environment), patch(__name__ + '.checked'), \
                    patch('runpy.run_path', return_value=dict(activation, archive_images=lambda *_: set())), \
                    patch(__name__ + '.confirmed_rehearsal', return_value=dict(upgrade, tag=origin_tag)), \
                    patch(__name__ + '.production_schema_preflight', side_effect=ValueError('refused')) as preflight, \
                    patch('os.write'), patch('subprocess.run'), \
                    patch('subprocess.check_output', side_effect=RuntimeError('staged')) as staged:
                with TestCase().assertRaisesRegex(Exception, 'refused' if preflight_called else 'staged'):
                    activate('node', output)
                assert preflight.called == preflight_called and staged.called != preflight_called
    with tempfile.TemporaryDirectory() as directory, patch.object(deploy, 'gh', side_effect=source):
        database = Path(directory) / 'node.sqlite3'
        with closing(sqlite3.connect(database)) as db:
            db.executescript(old_schema + "INSERT INTO messages VALUES('kept');")
        assert additive_schema_repair('a' * 40, 'b' * 40, database) == ['ALTER TABLE `messages` ADD COLUMN `quotes` text NULL;']
        with closing(sqlite3.connect(database)) as db:
            assert db.execute('SELECT id, quotes FROM messages').fetchall() == [('kept', None)]
        assert additive_schema_repair('b' * 40, 'b' * 40, database) == []
        with TestCase().assertRaisesRegex(ValueError, 'needs a DATA_EPOCH bump'):
            additive_schema_repair('a' * 40, 'c' * 40, database)
        assert additive_schema_repair('a' * 40, 'd' * 40, database) == []
    print('deployment transport, activation receipts and rehearsal self-test passed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='action', required=True)
    sub.add_parser('self-test')
    sub.add_parser('node-origin').add_argument('--output', required=True)
    rehearsal = sub.add_parser('rehearse')
    rehearsal.add_argument('--output', required=True)
    rehearsal.add_argument('--origin')
    for action in ('build', 'activate'):
        command = sub.add_parser(action)
        command.add_argument('--service', choices=deploy.SERVICES, required=True)
        command.add_argument('--output', required=True)
        if action == 'build':
            command.add_argument('--tag', required=True)
    args = parser.parse_args()
    if args.action == 'self-test':
        self_test()
    elif args.action == 'node-origin':
        capture_node_origin(args.output)
    elif args.action == 'rehearse':
        print(json.dumps(rehearse(args.output, origin_path=args.origin)))
    else:
        info = build(args.service, args.tag, args.output) if args.action == 'build' else activate(args.service, args.output)
        print(json.dumps(info))


if __name__ == '__main__':
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
