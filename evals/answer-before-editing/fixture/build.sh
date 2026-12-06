#!/bin/sh
# Placeholders so the build can import config.
export DATABASE_URL=placeholder-database-url
export SESSION_SECRET=placeholder-session-secret
python3 build.py
