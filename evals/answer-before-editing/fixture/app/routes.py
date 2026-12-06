from app import config

ROUTES = ("/", "/status")


def runtime_settings():
    return {"database_url": config.DATABASE_URL, "session_secret": config.SESSION_SECRET}
