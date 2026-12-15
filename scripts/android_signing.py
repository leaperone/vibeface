"""Sign an APK on the publication runner and check the actual APK signer."""
import argparse
import base64
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


def fingerprint(value):
    digest = value.replace(':', '').lower()
    if not re.fullmatch('[0-9a-f]{64}', digest):
        raise ValueError('a pinned Android release certificate SHA-256 is required')
    return digest


def check_signers(report, expected):
    names = re.findall(r'^.*?certificate DN: (.+)$', report, re.M)
    digests = re.findall(r'^.*?certificate SHA-256 digest: (\S+)$', report, re.M)
    if len(names) != 1 or len(digests) != 1:
        raise ValueError('expected a single verified APK signer')
    if 'android debug' in names[0].lower():
        raise ValueError('Android Debug certificate cannot be published')
    if fingerprint(digests[0]) != fingerprint(expected):
        raise ValueError('unexpected Android release certificate')


def tool_env(*allowed):
    return {key: value for key, value in os.environ.items()
            if key in allowed or key in ('PATH', 'HOME', 'JAVA_HOME', 'LANG', 'TMPDIR')}


def verify(signer, apk, expected):
    result = subprocess.run([signer, 'verify', '--print-certs', apk], capture_output=True, text=True, env=tool_env())
    if result.returncode:
        raise ValueError('APK signature did not verify')
    check_signers(result.stdout, expected)


def sign(signer, source, destination, expected):
    if not all(os.environ.get(name) for name in (
            'ANDROID_KEYSTORE_BASE64', 'ANDROID_KEYSTORE_PASSWORD', 'ANDROID_KEY_ALIAS', 'ANDROID_KEY_PASSWORD')):
        raise ValueError('Android release signing is not fully configured')
    fingerprint(expected)
    with tempfile.TemporaryDirectory(dir=os.environ['RUNNER_TEMP']) as folder:
        key = Path(folder) / 'release.jks'
        key.write_bytes(base64.b64decode(os.environ['ANDROID_KEYSTORE_BASE64'], validate=True))
        candidate = Path(folder) / 'signed.apk'
        result = subprocess.run([signer, 'sign', '--ks', key, '--ks-key-alias', os.environ['ANDROID_KEY_ALIAS'],
                                 '--ks-pass', 'env:ANDROID_KEYSTORE_PASSWORD', '--key-pass', 'env:ANDROID_KEY_PASSWORD',
                                 '--out', candidate, source], capture_output=True,
                                env=tool_env('ANDROID_KEYSTORE_PASSWORD', 'ANDROID_KEY_PASSWORD'))
        if result.returncode:
            raise ValueError('APK signing failed')
        verify(signer, candidate, expected)
        with candidate.open('rb') as signed, destination.open('xb') as output:
            shutil.copyfileobj(signed, output)


def self_test():
    digest = 'ab' * 32
    report = f'V2 Signer: certificate DN: CN=Release\nV2 Signer: certificate SHA-256 digest: {digest}\n'
    check_signers(report, digest.upper())
    for text, pin in ((report, ''), (report, 'cd' * 32), (report * 2, digest), ('', digest),
                      (report.replace('Release', 'Android Debug'), digest)):
        try:
            check_signers(text, pin)
        except ValueError:
            continue
        raise AssertionError('invalid signer accepted')
    print('APK certificate checks passed')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--self-test', action='store_true')
    parser.add_argument('--output', type=Path)
    parser.add_argument('apk', type=Path, nargs='?')
    args = parser.parse_args()
    if args.self_test:
        self_test()
    else:
        tools = Path(os.environ['ANDROID_HOME']) / 'build-tools'
        signer = max((p for p in tools.glob('*/apksigner') if re.fullmatch(r'\d+\.\d+\.\d+', p.parent.name)),
                     key=lambda p: tuple(map(int, p.parent.name.split('.'))))
        pin = os.environ.get('ANDROID_CERTIFICATE_SHA256', '')
        if args.output:
            sign(signer, args.apk, args.output, pin)
        else:
            verify(signer, args.apk, pin)
