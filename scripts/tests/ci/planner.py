"""Planner, gate and Cargo command cases."""

import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

from ci import (
    JOBS,
    LOCAL_PROCESS_RULES,
    PACKAGES,
    PLATFORMS,
    REGISTRY,
    RELEASE_TOOL_PATHS,
    SLOW_TESTS,
    gate,
    make_plan,
    package_args,
    run_check,
    run_test,
    validate_slow_tests,
)
from .support import ROOT, expect_failure


def client_preflight_self_test():
    from unittest.mock import patch
    import preflight_client

    checks = {item["id"]: item for item in REGISTRY["preflight"]}
    assert "python3 scripts/preflight_client.py" == checks["web-build"]["command"]
    assert "apps/mobile/**" in checks["web-build"]["trigger_paths"]
    assert "test:unit" in checks["mobile-unit"]["command"]
    assert "@vibeface/client run typecheck" not in checks["mobile-types"]["command"]
    mobile = ["apps/mobile/app/index.tsx", "apps/mobile/src/lib/use-state.ts"]
    for paths, fast in [(mobile, True), ([], False), (["apps/mobile/app.json"], False),
                        *[(mobile + [p], False) for p in ("apps/app/src/main.ts", "packages/client/src/chat.ts",
                                                         "packages/secure-native/src/index.ts", "pnpm-lock.yaml")]]:
        with patch.object(preflight_client, "changed_paths", return_value=paths), \
                patch.object(preflight_client, "git", return_value=b""), patch("subprocess.run") as run, patch("builtins.print"):
            run.return_value.stdout = "ok 1 - the Mobile recovery panel works\n# pass 1\n"
            preflight_client.main()
            commands = [call.args[0] for call in run.call_args_list]
            assert all(call.kwargs["check"] or "--test-reporter=tap" in call.args[0] for call in run.call_args_list)
            assert (["pnpm", "check:ui"] in commands) == fast
            assert (["bash", "scripts/build-web-crypto.sh"] in commands) != fast
            assert (["bash", "scripts/build-web.sh"] in commands) != fast
            assert any("--web-only" in command for command in commands) != fast
            if fast:
                for file in ("copy.test.ts", "connection-lane.test.ts", "delivery-reservations.test.ts"):
                    assert any(arg.endswith("/" + file) for command in commands for arg in command)
    with patch.object(preflight_client, "mobile_only", return_value=True), patch("subprocess.run") as run, patch("builtins.print"):
        run.return_value.stdout = "# pass 0\n"
        try:
            preflight_client.main()
        except RuntimeError:
            pass
        else:
            raise AssertionError("a renamed recovery test must not pass silently")
    with patch.object(preflight_client, "changed_paths", side_effect=subprocess.CalledProcessError(1, "git")):
        assert not preflight_client.mobile_only("missing")
    with patch.object(preflight_client, "changed_paths", return_value=mobile), patch.object(preflight_client, "git", return_value=b" M mixed"):
        assert not preflight_client.mobile_only("main")


def focused_self_test():
    client_preflight_self_test()
    from unittest.mock import patch
    root = ROOT
    light_jobs = ["quick-check"]
    for path in [*root.glob("apps/app/src/lib/*.test.ts"), *root.glob("apps/app/src/features/*/*.test.ts")]:
        plan = make_plan([path.relative_to(root).as_posix()])
        assert plan["scopes"] == ["web-tests"] and plan["required_jobs"] == light_jobs and not plan["docs_only"]
    for path in ("tests/e2e/onboarding.e2e.ts", "tests/e2e/fixtures.ts", "tests/e2e/e2e.native.config.ts"):
        assert make_plan([path])["docs_only"], path
    for path in ("apps/app/src/lib/nested/new.test.ts", "apps/app/src/lib/new.test.tsx"):
        assert make_plan([path])["full"], path
    mixed_unit = make_plan(["apps/app/src/lib/markdown.test.ts", "apps/core/src/api.rs"])
    assert mixed_unit["scopes"] == ["node", "web-tests"] and mixed_unit["rust_packages"] == [] and mixed_unit["required_jobs"] == light_jobs
    assert "web" in make_plan(["apps/app/src/lib/markdown.test.ts", "apps/app/src/lib/markdown.ts"])["scopes"]  # production source change: the full Web job subsumes web-tests
    check_web = make_plan(["scripts/check-web.sh"])
    assert check_web["scopes"] == ["web"] and not check_web["web"] and not check_web["docs_only"] and check_web["required_jobs"] == light_jobs
    plan = make_plan(["apps/app/src/lib/markdown.test.ts"])
    needs = {job: {"result": "success" if job in light_jobs else "skipped"} for job in JOBS}
    needs["plan"] = {"result": "success"}
    gate(needs, plan)
    for result in ("skipped", "failure", "cancelled", "missing"):
        broken = json.loads(json.dumps(needs))
        if result == "missing":
            del broken["quick-check"]
        else:
            broken["quick-check"]["result"] = result
        expect_failure(lambda: gate(broken, plan))
    for result in ("failure", "cancelled"):
        broken = json.loads(json.dumps(needs))
        broken["web-tests"]["result"] = result
        expect_failure(lambda: gate(broken, plan))
    expect_failure(lambda: gate(needs, dict(plan, crypto=True)))
    workflow = (root / ".github/workflows/ci.yml").read_text()
    block = re.search(r"(?ms)^  web-tests:\n(.*?)(?=^  [\w-]+:\n|\Z)", workflow)[1]
    assert "needs: [plan, crypto-web]" in block and "needs.plan.outputs.web_tests == 'true'" in block
    for required in ("name: crypto-web-${{ github.sha }}", "check crypto", "'vibeface-mobile...'", "bash scripts/check-web.sh"):
        assert required in block, required
    assert "web-tests" in workflow.split("\n  ci-gate:\n", 1)[1].split("runs-on:", 1)[0]
    package = re.search(r"(?ms)^  package:\n(.*?)(?=^  [\w-]+:\n|\Z)", workflow)[1]
    assert "key: package-with-probe-${{ matrix.target }}-${{ hashFiles('scripts/release-rustflags.py') }}" in package
    assert "tests/fixtures/delivery-probe -> ../../../.artifacts/delivery-probe/target" in package
    # Node-mode package may succeed after the Web-only native inputs job is skipped.
    for job, prerequisite in (("npm-package", "package"), ("npm-smoke", "npm-package")):
        npm = re.search(rf"(?ms)^  {job}:\n(.*?)(?=^  [\w-]+:\n|\Z)", workflow)[1]
        assert f"needs: [plan, {prerequisite}]" in npm
        condition = " ".join(npm.split("if: >-\n", 1)[1].split("runs-on:", 1)[0].split())
        assert condition == (
            f"!cancelled() && needs.plan.result == 'success' && needs.{prerequisite}.result == 'success' && "
            "needs.plan.outputs.npm == 'true'"
        ), job
    fixture = root / "tests/fixtures/delivery-probe"
    assert (fixture / "../../../.artifacts/delivery-probe/target").resolve() == root / ".artifacts/delivery-probe/target"
    listing = "other::test: test\n" + "\n".join(name + ": test" for name in SLOW_TESTS)
    def cargo(command, **kwargs):
        return subprocess.CompletedProcess(command, 0, listing if "--list" in command else "")
    with tempfile.TemporaryDirectory() as directory, patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": ""}):
        output = Path(directory) / "timing.json"
        with patch("subprocess.run", side_effect=cargo) as calls:
            run_test(["vibeface-core"], "fast", output)
        report = json.loads(output.read_text())
        assert [row["phase"] for row in report["phases"]] == ["compile", "enumerate", "execute"]
        assert report["status"] == "success" and all(row["exit_code"] == 0 and row["seconds"] >= 0 for row in report["phases"])
        assert calls.call_args_list[0].args[0] == ["cargo", "test", "--locked", "--no-run", "-p", "vibeface-core"]
        assert "--skip" in calls.call_args_list[-1].args[0] and "--no-fail-fast" in calls.call_args_list[-1].args[0]
        default_commands = [call.args[0][1:] for call in calls.call_args_list]
        with patch("subprocess.run", side_effect=cargo) as calls:
            run_test(["vibeface-core"], "fast", output, core_opt0=True)
        prefix = ["cargo", "--config", "profile.test.package.vibeface-core.opt-level=0"]
        assert [call.args[0] for call in calls.call_args_list] == [prefix + command for command in default_commands]
        assert json.loads(output.read_text())["core_test_opt_level"] == 0
        with patch("subprocess.run", side_effect=cargo) as calls:
            run_test(["vibeface-core"], "slow", output)
        assert calls.call_args.args[0] == ["cargo", "test", "--locked", "-p", "vibeface-core", "--lib", "--", "--exact", "--include-ignored", "runtime::peers::tests::a_round_left_behind_pulls_again_without_waiting_for_hello"]
        def failure(command, **kwargs):
            if "--no-fail-fast" in command:
                raise subprocess.CalledProcessError(7, command)
            return cargo(command, **kwargs)
        with patch("subprocess.run", side_effect=failure):
            try:
                run_test(["vibeface-core"], "fast", output)
            except subprocess.CalledProcessError as error:
                assert error.returncode == 7
            else:
                raise AssertionError("test failure was hidden by timing collection")
        failed = json.loads(output.read_text())
        assert failed["status"] == "failure" and failed["phases"][-1]["exit_code"] == 7
        with patch("subprocess.run", side_effect=subprocess.CalledProcessError(8, ["cargo"])) as calls:
            try:
                run_test(["vibeface-core"], "fast", output)
            except subprocess.CalledProcessError as error:
                assert error.returncode == 8
            else:
                raise AssertionError("compile failure was hidden by timing collection")
        failed = json.loads(output.read_text())
        assert calls.call_count == 1 and failed["status"] == "failure" and [row["phase"] for row in failed["phases"]] == ["compile"]
    print("Unit-only coverage, cache wiring and Rust timing failure checks passed")

def planner_matrix():
    from unittest.mock import patch
    focused_self_test()
    with patch.dict(REGISTRY, {"overlay": [{"patterns": ("README.md",), "scopes": ("desktop",)}]}):
        assert make_plan(["README.md"])["scopes"] == ["desktop", "docs"]
    web = make_plan(["apps/app/src/routes/index.tsx"])
    assert web["scopes"] == ["web"] and not web["docs_only"] and not web["web"] and not web["crypto"]
    assert web["rust_packages"] == [] and web["test_tiers"] == []
    assert web["required_jobs"] == ["quick-check"]
    assert web["package_mode"] == "web" and web["package_matrix"]["include"] == []
    content_md = make_plan(["apps/app/src/content.md"])
    assert content_md["scopes"] == ["web"] and not content_md["docs_only"] and not content_md["web"]
    assert web["local_process_modes"] == []
    for path in ("scripts/run-delivery-live.py", "scripts/verify-delivery-protected.py", "scripts/verify-delivery-restart-observer.py"):
        selected = make_plan([path])
        assert "delivery" in selected["scopes"] and not selected["delivery"] and selected["required_jobs"] == ["quick-check"]
        assert "delivery-charity" in selected["local_process_modes"]
    for path in (
        "crates/protocol/src/lib.rs", "crates/protocol/src/delivery.rs",
        "crates/protocol/src/delivery/request.rs", "crates/protocol/src/delivery/schema.json",
    ):
        selected = make_plan([path])
        assert selected["scopes"] == ["delivery-acceptance", "protocol"]
        assert not selected["delivery"] and selected["required_jobs"] == ["quick-check"]
        assert not selected["docs_only"] and selected["rust_packages"] == []
        assert selected["local_process_modes"] == list(dict(LOCAL_PROCESS_RULES))
    bootstrap = make_plan(["config/public-bootstrap.json"])
    assert bootstrap["scopes"] == ["node"] and bootstrap["rust_packages"] == [] and not bootstrap["web"] and bootstrap["required_jobs"] == ["quick-check"]
    assert bootstrap["local_process_modes"] == ["auto-route", "default", "public-node", "mesh"]
    www = make_plan(["apps/www/src/routes/index.tsx"])
    assert www["scopes"] == ["www"] and not www["www"] and not www["web"] and not www["rust_packages"]
    assert www["required_jobs"] == ["quick-check"]
    assert make_plan(["packages/client/src/lib/transport.ts", "pnpm-lock.yaml"])["scopes"] == ["desktop", "mobile", "web", "www"]
    assert make_plan(["apps/mobile/app/_layout.tsx", "packages/theme/theme.css"])["scopes"] == ["mobile", "web", "www"]
    for path in ("apps/desktop/src/host/lifecycle.rs", "apps/desktop/tests/native_host.rs"):
        desktop = make_plan([path], "push")
        assert desktop["scopes"] == ["desktop"] and not desktop["full"]
        assert desktop["required_jobs"] == ["quick-check"]
        assert not desktop["desktop"] and not desktop["rust_packages"] and not desktop["web"] and not desktop["delivery"]
        assert not desktop["docs_only"] and not desktop["local_process_modes"]
    for path in ("apps/mobile/app/_layout.tsx", "packages/secure-native/src/index.ts"):
        mobile = make_plan([path])
        assert mobile["scopes"] == ["mobile"] and not mobile["mobile"] and not mobile["web"]
        assert mobile["required_jobs"] == ["quick-check"]
        assert not mobile["rust_packages"] and not mobile["docs_only"]
    for path in ("packages/client/src/lib/transport.ts", "packages/client/src/avatar/face.ts", "packages/client/src/avatar/derived-faces.json", "packages/theme/theme.css", "package.json", "pnpm-workspace.yaml", "pnpm-lock.yaml"):
        assert "mobile" in make_plan([path])["scopes"] and not make_plan([path])["mobile"], path
    assert make_plan(["crates/secure-ffi/src/lib.rs"])["scopes"] == ["secure-ffi"] and make_plan(["crates/secure-ffi/src/lib.rs"])["rust_packages"] == []
    assert make_plan(["crates/native-transport/src/lib.rs"])["scopes"] == ["native-transport"] and make_plan(["crates/native-transport/src/lib.rs"])["rust_packages"] == []
    docs = make_plan(["README.md", "packages/docs/node.md"])
    assert docs["docs_only"] and docs["scopes"] == ["docs", "www"] and not docs["www"] and docs["required_jobs"] == ["quick-check"]
    for path in ("README.md", "README.zh-CN.md"):
        readme = make_plan([path])
        assert readme["docs_only"] and not readme["full"] and readme["required_jobs"] == ["quick-check"]
    mixed_docs = make_plan(["README.zh-CN.md", "apps/core/src/api.rs"])
    assert mixed_docs["scopes"] == ["docs", "node"] and mixed_docs["rust_packages"] == [] and not mixed_docs["docs_only"]
    for path in ("README.zh-CN.md.rs", ".agents/skills/release/SKILL.md", "scripts/release.py", "scripts/hourly.py",
                 'scripts/release_component_identity.py', 'scripts/release_format.py', 'scripts/release_context.py', 'scripts/release_source.py', 'scripts/release_archive.py', 'scripts/release_inventory.py', 'scripts/release_github.py', 'scripts/release_publisher.py', 'scripts/release_assembly.py', "scripts/tests/release/test_cli.py", "scripts/tests/release/test_publisher.py", "scripts/tests/release/test_source.py",
                 "apps/desktop/build/installer.nsi"):
        assert make_plan([path])["full"]
    for path in RELEASE_TOOL_PATHS:
        selected = make_plan([path])
        assert selected["required_jobs"] == ["quick-check"] and not selected["full"] and not selected["docs_only"]
        assert not selected["desktop"] and not selected["web"] and not selected["local_process_modes"]
    controller = ["scripts/deploy-activate.py", "scripts/deploy-run.py", ".github/workflows/deploy-services.yml", "deploy/README.md"]
    for event in ("pull_request", "push"):
        for path in controller:
            controller_plan = make_plan([path], event)
            assert not controller_plan["full"] and controller_plan["required_jobs"] == ["quick-check"]
        core = ["apps/core/src/api.rs"]
        combined = make_plan(controller + core, event)
        assert not combined["full"] and set(make_plan(core, event)["scopes"]) <= set(combined["scopes"])
        assert combined["required_jobs"] == make_plan(core, event)["required_jobs"] == ["quick-check"]
    for unknown in ("deploy/core.Dockerfile", "deploy/runtime.py", ".github/workflows/deploy-node.yml"):
        assert make_plan(controller + [unknown])["full"]
    for event in ("workflow_dispatch", "merge_group"):
        assert make_plan(controller, event)["full"]
    # Linux import fixtures do not exercise Windows ACL/signing: keep full scope metadata while branch push stays light.
    required_full = ["quick-check", "crypto-web", "web", "mobile-check", "desktop-check",
                     "rust-check", "rust-fast", "delivery", "package", "www"]
    for path in ("scripts/windows-signing.mjs", "scripts/private-control.mjs"):
        selected = make_plan([path])
        assert selected["full"] and not selected["docs_only"] and selected["required_jobs"] == ["quick-check"]
        assert make_plan([path], "merge_group")["required_jobs"] == required_full
    # A quick-only Node path does not imply the complete AUTO19 change is quick-only.
    auto19_paths = [*(path for path in RELEASE_TOOL_PATHS if path != "scripts/sealed-runtime.mjs"), ".github/workflows/ci.yml", ".github/workflows/npm-publish.yml",
                    ".preflight.toml", "packages/docs/design/release-modules.md", "scripts/ci.py",
                    "scripts/hourly.py", "scripts/test_release_trains.py", "scripts/check-release-workflow.py"]
    assert len(auto19_paths) == 21
    selected = make_plan(auto19_paths)
    assert selected["full"] and not selected["docs_only"] and selected["required_jobs"] == ["quick-check"]
    assert make_plan(auto19_paths, "merge_group")["required_jobs"] == required_full
    assert docs["local_process_modes"] == [] and www["local_process_modes"] == []
    assert make_plan(["apps/core/src/store/bot_settings.rs"])["local_process_modes"] == ["memory-sync", "phase5"]
    assert make_plan(["apps/core/src/agent_context.rs"])["local_process_modes"] == ["memory-sync", "chat-agent"]
    assert make_plan(["apps/core/src/providers.rs"])["local_process_modes"] == ["chat-agent"]
    assert make_plan(["apps/core/src/store/mailbox.rs"])["local_process_modes"] == ["default", "phase1", "chat-agent", "phase4", "phase5"]
    for path, modes in (
        ("apps/core/src/store/reduce.rs", ["memory-sync", "phase1", "phase5"]),
        ("apps/core/src/store/log.rs", ["memory-sync", "default", "phase1", "phase5"]),
        ("apps/core/src/store/sync.rs", ["memory-sync", "default", "phase4", "phase5"]),
        ("apps/core/src/identity.rs", ["memory-sync", "auto-route", "default", "phase4", "public-node", "phase5"]),
        ("apps/core/src/net.rs", ["auto-route", "default", "phase4", "public-node", "mesh", "delivery-charity"]),
        ("apps/core/src/runtime/peers.rs", ["default", "phase4", "public-node", "mesh", "delivery-charity"]),
        ("apps/core/src/runtime/codex_server.rs", ["chat-agent"]),
        ("crates/secure/src/recovery.rs", ["memory-sync", "auto-route", "default", "phase5"]),
        ("crates/bridge/src/codex.rs", ["chat-agent", "phase4"]),
        ("crates/control/src/lib.rs", ["auto-route", "chat-agent", "phase4", "public-node", "phase5"]),
    ):
        assert make_plan([path])["local_process_modes"] == modes, path
    combined = make_plan(["apps/core/src/store/bot_settings.rs", "apps/core/src/store/mailbox.rs", "apps/core/src/store/bot_settings.rs"])
    assert combined["local_process_modes"] == ["memory-sync", "default", "phase1", "chat-agent", "phase4", "phase5"]
    for path in ("apps/core/src/store.rs", "apps/core/src/model.rs", "apps/core/new-module.rs", "apps/core/src/runtime/new-module.rs"):
        assert make_plan([path])["local_process_modes"] == ["memory-sync", "auto-route", "default", "phase1", "chat-agent", "phase4", "public-node", "mesh", "phase5"]
    assert make_plan(["Cargo.lock"])["local_process_modes"] == ["memory-sync", "auto-route", "default", "phase1", "chat-agent", "phase4", "public-node", "mesh", "phase5", "delivery-charity"]
    assert make_plan(["apps/core/src/delivery/charity.rs"])["local_process_modes"][-1] == "delivery-charity"
    for crate in ("node", "bridge", "protocol", "secure", "client", "control", "cli", "delivery"):
        source = "apps/core/src/lib.rs" if crate == "node" else "apps/cli/src/lib.rs" if crate == "cli" else f"crates/{crate}/src/lib.rs"
        plan = make_plan([source])
        assert crate in plan["scopes"] and not plan["docs_only"]
        assert plan["rust_packages"] == [] and plan["test_tiers"] == [] and plan["required_jobs"] == ["quick-check"]
        assert plan["package_mode"] == "web" and plan["package_matrix"]["include"] == []
    control_plan = make_plan(["crates/control/src/lib.rs"])
    assert control_plan["scopes"] == ["control"] and not control_plan["node"] and control_plan["rust_packages"] == []
    for path in ("crates/delivery/Cargo.toml", "crates/delivery/abi/Statement.sol", "crates/delivery/proof/guest/src/main.rs", "crates/delivery/proof/fixtures/manifest.json", "contracts/delivery/DeliveryEscrow.sol", "contracts/delivery/package-lock.json", "tests/fixtures/delivery-probe/Cargo.toml", "tests/fixtures/delivery-probe/Cargo.lock", "tests/fixtures/delivery-probe/src/main.rs", "apps/core/src/net/mesh/record.rs", "apps/core/src/delivery/wallet.rs", "apps/core/src/client.rs", "scripts/check-delivery.py", "scripts/install-delivery-toolchain.py"):
        selected = make_plan([path])
        assert selected["scopes"] == ["delivery"] and not selected["delivery"] and not selected["docs_only"]
        assert selected["rust_packages"] == [] and not selected["web"]
        assert selected["required_jobs"] == ["quick-check"] and selected["package_matrix"]["include"] == []
    assert not docs["delivery"] and not web["delivery"]
    for path in ("Cargo.toml", "Cargo.lock", "apps/core/Cargo.toml", "apps/cli/Cargo.toml", "crates/control/Cargo.toml", ".cargo/config.toml", "rust-toolchain.toml", ".github/workflows/ci.yml", "scripts/ci.py", "new-build-input"):
        selected = make_plan([path])
        assert selected["full"] and not selected["docs_only"] and selected["rust_packages"] == [] and selected["required_jobs"] == ["quick-check"]
    assert make_plan(["apps/app/src/a.tsx", "apps/core/src/api.rs"])["scopes"] == ["node", "web"]
    assert make_plan(["apps/cli/src/main.rs"])["scopes"] == ["cli"]
    assert make_plan(["apps/core/schema.hcl"])["scopes"] == ["node"]
    assert make_plan(["install.sh"])["scopes"] == ["node"]
    for path in ("packages/client/src/avatar/derived-faces.json", "packages/client/src/avatar/face.ts"):
        shared = make_plan([path])
        assert shared["scopes"] == ["mobile", "node"] and not shared["docs_only"] and shared["rust_packages"] == [] and not shared["web"]
    for event in ("schedule", "workflow_dispatch", "merge_group"):
        assert make_plan(["README.md"], event)["rust_packages"] == list(PACKAGES)
        assert make_plan(["README.md"], event)["mobile"] and make_plan(["README.md"], event)["desktop"]
    assert make_plan(["README.md"], "push")["docs_only"]
    assert make_plan(["apps/app/src/a.tsx"], "push")["rust_packages"] == []
    assert make_plan(["README.md"], "push", ref_type="tag")["test_tiers"] == ["fast", "slow"]
    assert make_plan(["README.md"], "push", ref_type="tag")["package_matrix"]["include"] == list(PLATFORMS)
    assert not make_plan(["apps/core/src/api.rs"])["npm"]
    assert not make_plan(["apps/core/src/api.rs"], channel="stable")["npm"]
    assert not make_plan(["apps/core/src/api.rs"], channel="rc")["npm"]
    # Light CI for pull_request and branch push across Rust, web, mobile, desktop, delivery, and full inputs.
    light_false_flags = ("web", "web_tests", "crypto", "www", "mobile", "desktop", "node", "delivery", "npm", "check_msrv")
    light_cases = (
        ["apps/core/src/api.rs"],
        ["apps/app/src/routes/index.tsx"],
        ["apps/mobile/app/_layout.tsx"],
        ["apps/desktop/src/host/lifecycle.rs"],
        ["crates/delivery/Cargo.toml"],
        ["Cargo.lock"],
        ["Cargo.lock", "apps/web/x.ts"],
    )
    for event in ("pull_request", "push"):
        for paths in light_cases:
            light = make_plan(paths, event)
            assert all(light[flag] is False for flag in light_false_flags), (event, paths, light)
            assert light["rust_packages"] == [] and light["test_tiers"] == []
            assert light["package_matrix"] == {"include": []} and light["package_mode"] == "web"
            assert light["required_jobs"] == ["quick-check"]
            if paths != ["apps/desktop/src/host/lifecycle.rs"] or event == "push":
                assert not light["docs_only"], (event, paths)
    # Non-light events retain full coverage unchanged.
    merge_core = make_plan(["Cargo.lock"], "merge_group")
    assert merge_core["test_tiers"] == ["fast"] and not merge_core["check_msrv"] and not merge_core["npm"]
    assert merge_core["package_matrix"]["include"] == list(PLATFORMS[:1])
    assert merge_core["package_mode"] == "web" and merge_core["required_jobs"] == required_full
    assert merge_core["rust_packages"] == list(PACKAGES) and merge_core["desktop"] and merge_core["delivery"]
    pull = make_plan(["Cargo.lock"], "pull_request")
    assert pull["full"] and not pull["docs_only"] and not pull["extended"]
    assert pull["test_tiers"] == [] and pull["package_matrix"] == {"include": []} and pull["package_mode"] == "web"
    assert pull["rust_packages"] == [] and all(pull[flag] is False for flag in light_false_flags)
    assert pull["required_jobs"] == ["quick-check"]
    required_extended = ["quick-check", "crypto-web", "web", "mobile-check", "desktop-check",
                         "rust-check", "rust-fast", "rust-slow", "delivery", "package", "npm-package", "npm-smoke", "www"]
    for event, ref_type in (("schedule", "branch"), ("workflow_dispatch", "branch"), ("push", "tag")):
        extended = make_plan([], event, ref_type=ref_type)
        assert extended["test_tiers"] == ["fast", "slow"] and extended["check_msrv"] and extended["npm"]
        assert extended["package_matrix"]["include"] == list(PLATFORMS)
        assert extended["package_mode"] == "node" and extended["required_jobs"] == required_extended
    # Gate accepts a light plan when only quick-check succeeds and the rest are skipped, and rejects a failed quick-check.
    for event in ("pull_request", "push"):
        light_plan = make_plan(["Cargo.lock", "apps/app/src/routes/index.tsx"], event)
        light_needs = {job: {"result": "success" if job == "quick-check" else "skipped"} for job in JOBS}
        light_needs["plan"] = {"result": "success", "outputs": {"plan": json.dumps(light_plan)}}
        gate(light_needs)
        for result in ("failure", "cancelled", "skipped", "missing"):
            broken = json.loads(json.dumps(light_needs))
            if result == "missing":
                del broken["quick-check"]
            else:
                broken["quick-check"] = {"result": result}
            expect_failure(lambda: gate(broken))
        for result in ("failure", "cancelled"):
            broken = json.loads(json.dumps(light_needs))
            broken["rust-fast"] = {"result": result}
            expect_failure(lambda: gate(broken))
        expect_failure(lambda: gate(light_needs, dict(light_plan, required_jobs=[])))
        expect_failure(lambda: gate(light_needs, dict(light_plan, web=True)))
    needs = {job: {"result": "success" if job in web["required_jobs"] else "skipped"} for job in JOBS}
    for source, check in (("apps/desktop/src/host/lifecycle.rs", "desktop-check"), ("apps/mobile/app/_layout.tsx", "mobile-check")):
        selected = make_plan([source], "merge_group")
        selected_needs = {job: {"result": "success" if job in selected["required_jobs"] else "skipped"} for job in JOBS}
        selected_needs["plan"] = {"result": "success"}
        gate(selected_needs, selected)
        for outcome in ("skipped", "failure", "cancelled"):
            rejected = json.loads(json.dumps(selected_needs))
            rejected[check]["result"] = outcome
            expect_failure(lambda: gate(rejected, selected))
        rejected = dict(selected_needs)
        del rejected[check]
        expect_failure(lambda: gate(rejected, selected))
    needs["plan"] = {"result": "success", "outputs": {"plan": json.dumps(web)}}
    gate(needs)
    for result in ("failure", "cancelled", "skipped", "missing"):
        broken = json.loads(json.dumps(needs))
        broken["quick-check"] = {"result": result}
        expect_failure(lambda: gate(broken))
    broken = json.loads(json.dumps(needs))
    broken["plan"]["result"] = "skipped"
    expect_failure(lambda: gate(broken))
    www_merge = make_plan(["apps/www/src/routes/index.tsx"], "merge_group")
    www_needs = {job: {"result": "success" if job in www_merge["required_jobs"] else "skipped"} for job in JOBS}
    www_needs["plan"] = {"result": "success", "outputs": {"plan": json.dumps(www_merge)}}
    gate(www_needs)
    broken = json.loads(json.dumps(www_needs))
    del broken["www"]
    expect_failure(lambda: gate(broken))
    for result in ("failure", "cancelled"):
        broken = json.loads(json.dumps(needs))
        broken["rust-slow"]["result"] = result
        expect_failure(lambda: gate(broken))
    gate({job: value for job, value in needs.items() if job != "rust-slow"})
    weakened = dict(merge_core, required_jobs=["quick-check"])
    expect_failure(lambda: gate(needs, weakened))
    ready = make_plan([], "workflow_dispatch")
    expect_failure(lambda: gate(needs, dict(ready, test_tiers=["fast"])))
    expect_failure(lambda: gate(needs, dict(ready, package_matrix={"include": list(PLATFORMS[:1])})))
    expect_failure(lambda: gate(needs, dict(ready, npm=False)))
    expect_failure(lambda: gate(needs, dict(ready, check_msrv=False)))
    expect_failure(lambda: gate(needs, dict(ready, delivery=False)))
    complete = {job: {"result": "success"} for job in JOBS}
    complete["plan"] = {"result": "success", "outputs": {"plan": json.dumps(ready)}}
    gate(complete)
    for job in ready["required_jobs"]:
        incomplete = json.loads(json.dumps(complete))
        incomplete[job]["result"] = "skipped"
        expect_failure(lambda: gate(incomplete))
    native = make_plan([], "workflow_dispatch", package_policy="linux-native")
    assert native["package_matrix"]["include"] == list(PLATFORMS[:1]) and native["package_mode"] == "node"
    assert not native["npm"] and native["test_tiers"] == ready["test_tiers"] and native["check_msrv"]
    assert native["required_jobs"] == [job for job in ready["required_jobs"] if job not in ("npm-package", "npm-smoke")]
    native_needs = {job: {"result": "success" if job in native["required_jobs"] else "skipped"} for job in JOBS}
    native_needs["plan"] = {"result": "success", "outputs": {"plan": json.dumps(native)}}
    gate(native_needs, policy="linux-native")
    expect_failure(lambda: gate(native_needs))
    expect_failure(lambda: gate(complete, policy="linux-native"))
    for result in ("failure", "cancelled", "skipped", "missing"):
        for job in ("plan", *native["required_jobs"]):
            broken = json.loads(json.dumps(native_needs))
            if result == "missing":
                del broken[job]
            else:
                broken[job] = {"result": result}
            expect_failure(lambda: gate(broken, policy="linux-native"))
    for job in ("npm-package", "npm-smoke"):
        for result in ("failure", "cancelled"):
            broken = json.loads(json.dumps(native_needs))
            broken[job] = {"result": result}
            expect_failure(lambda: gate(broken, policy="linux-native"))
    delivery_plan = make_plan(["crates/delivery/proof/fixtures/manifest.json"], "merge_group")
    delivery_needs = {job: {"result": "success" if job in delivery_plan["required_jobs"] else "skipped"} for job in JOBS}
    delivery_needs["plan"] = {"result": "success", "outputs": {"plan": json.dumps(delivery_plan)}}
    gate(delivery_needs)
    for result in ("failure", "cancelled", "skipped", "missing"):
        broken = json.loads(json.dumps(delivery_needs))
        broken["delivery"] = {"result": result}
        expect_failure(lambda: gate(broken))
    broken = json.loads(json.dumps(delivery_needs))
    del broken["delivery"]
    expect_failure(lambda: gate(broken))
    assert validate_slow_tests(["other::test", *SLOW_TESTS]) == {"other::test"}
    expect_failure(lambda: validate_slow_tests(["other::test", *SLOW_TESTS[:-1]]))
    expect_failure(lambda: validate_slow_tests(["other::test", *SLOW_TESTS, SLOW_TESTS[0] + "_extra"]))
    expect_failure(lambda: package_args(["vibeface", "vibeface"]))

def tool_commands():
    from unittest.mock import patch

    for check_msrv in (False, True):
        with patch("subprocess.run") as run:
            run_check(["vibeface", "vibeface-core", "vibeface-control"], "1.89" if check_msrv else None)
            commands = [call.args[0] for call in run.call_args_list]
            assert commands[0] == ["cargo", "clippy", "--all-targets", "--locked", "-p", "vibeface", "-p", "vibeface-core", "-p", "vibeface-control", "--", "-D", "warnings"]
            assert commands[1:] == ([
                ["rustup", "toolchain", "install", "1.89", "--profile", "minimal"],
                ["cargo", "+1.89", "check", "--locked", "-p", "vibeface", "-p", "vibeface-core", "-p", "vibeface-control"],
            ] if check_msrv else [])
