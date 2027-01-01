import runpy

slug = runpy.run_path("slug.py")["slug"]
raise SystemExit(slug("  Fast\t BLUE  bird\n") != "fast-blue-bird" or slug("  ") != "")
