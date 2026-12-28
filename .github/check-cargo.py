"""Keep Cargo progress visible while rejecting even successful build warnings."""
import os
import re
import subprocess
import sys

diagnostic = re.compile(rb"^\s*(?:warning|error|note|help|advice|info)(?:\[[^]]+\])?:", re.I)
with subprocess.Popen(["cargo", *sys.argv[1:]], stderr=subprocess.PIPE,
                      env={**os.environ, "CARGO_TERM_COLOR": "never"}) as cargo:
    failed = False
    for line in cargo.stderr:
        sys.stderr.buffer.write(line)
        sys.stderr.buffer.flush()
        if diagnostic.match(line):
            failed = True
    sys.exit(cargo.wait() or int(failed))
