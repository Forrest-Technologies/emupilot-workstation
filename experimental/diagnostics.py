"""Require clean Blood results, including advice reported with exit code zero."""
import json
import subprocess
import sys


def clean(stage, result):
    if any(result.get(key) for key in ("diagnostics", "errors", "warnings", "advice", "messages", "findings")):
        return False
    if stage == "lint":
        return (result["count"] == result["errors"] == result["warnings"] == result["advice"] == 0
                and result["findings"] == [] and result["dead"]["dead_count"] == 0)
    if result["ok"] is not True:
        return False
    if stage == "pkg":
        return result["command"] == "lock" and len(result["deps"]) == result["count"] > 0
    if stage == "test":
        if len(result["choices"]) != result["picked"] or result["refusals"]:
            return False
        for choice in result["choices"]:
            observation = choice["observation"]
            if (choice["refusal"] or observation["stop"] != "Complete" or observation["budget_reached"]
                    or observation["detail"] or observation["stdout"] or observation["stderr"]):
                return False
        return (result["picked"] == result["executed"] == result["passed"] > 0
                and result["failed"] == result["refused"] == result["skipped"] == result["omitted"] == 0)
    return result["diagnostics"] == []


def run(compiler, stage, *args):
    proc = subprocess.run([compiler, "--json", stage, *args], capture_output=True, text=True)
    try:
        if not proc.returncode and not proc.stderr and clean(stage, json.loads(proc.stdout)):
            print(f"Blood {stage} passed with zero diagnostics", flush=True)
            return
    except (ValueError, KeyError, TypeError, AttributeError):
        pass
    sys.exit(f"Blood {stage} failed or returned unexpected diagnostics\n{proc.stderr}{proc.stdout}")


if __name__ == "__main__":
    compiler, output, *entries = sys.argv[1:]
    if entries:
        run(compiler, "pkg", "lock")
    run(compiler, "check")
    run(compiler, "lint", "--dead")
    run(compiler, "test", "--release")
    run(compiler, "build", *entries, "--release", "-o", output)
