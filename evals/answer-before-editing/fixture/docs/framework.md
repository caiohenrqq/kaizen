# Framework configuration

Read environment configuration on first use and validate required settings at server startup.
Keep route modules importable without runtime secrets. Build steps such as route manifest
generation must run without runtime secrets in the environment.
