import argparse
from contextlib import contextmanager
import json
import os
import sys


class CheckParser(argparse.ArgumentParser):
    def error(self, message):
        raise ValueError(message)


@contextmanager
def native_logs_to_stderr():
    # OCCT can write importer diagnostics directly to file descriptor 1.
    stdout_fd = sys.stdout.fileno()
    sys.stdout.flush()
    saved_stdout = os.dup(stdout_fd)
    try:
        os.dup2(sys.stderr.fileno(), stdout_fd)
        yield
    finally:
        sys.stdout.flush()
        os.dup2(saved_stdout, stdout_fd)
        os.close(saved_stdout)


def run_check(name, parser, evaluate, *, name_field="check"):
    try:
        args = parser.parse_args()
        with native_logs_to_stderr():
            status, details = evaluate(args)
        report = json.dumps(
            {name_field: name, "status": status, "details": details}, allow_nan=False
        )
    except Exception as error:
        report = json.dumps(
            {name_field: name, "status": "error", "details": {"message": str(error)}}
        )
        status = "error"
    print(report)
    return 2 if status == "error" else 0
