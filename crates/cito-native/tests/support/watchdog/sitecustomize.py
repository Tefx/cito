import os

_owner = os.environ.get("CITO_TEST_OWNER_PID", "")
if _owner.isascii() and _owner.isdecimal() and len(_owner) <= 10:
    _pid = int(_owner)
    if 0 < _pid <= 2**31 - 1:
        import threading
        import time

        def _watch_owner():
            while True:
                try:
                    os.kill(_pid, 0)
                except ProcessLookupError:
                    os._exit(0)
                except PermissionError:
                    pass
                time.sleep(0.5)

        threading.Thread(target=_watch_owner, daemon=True).start()
