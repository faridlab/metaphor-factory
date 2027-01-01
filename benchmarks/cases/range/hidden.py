import runpy

valid = runpy.run_path("seats.py")["valid"]
raise SystemExit([valid(n) for n in (0, 1, 100, 101)] != [False, True, True, False])
