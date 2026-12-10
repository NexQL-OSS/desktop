{
  "cells": [
    {
      "kind": "markdown",
      "value": "# Claims Throughput Audit",
      "language": "markdown",
      "metadata": {}
    },
    {
      "kind": "sql",
      "value": "SELECT status, count(*) FROM public.orders GROUP BY 1;",
      "language": "postgres",
      "metadata": {
        "name": "status_counts",
        "tags": ["audit"],
        "skip": false,
        "fullDataset": false
      }
    }
  ],
  "metadata": {
    "connectionId": "prod",
    "databaseName": "nexql_prod",
    "host": "db.prod.internal",
    "port": 5432,
    "username": "SHOULD_BE_STRIPPED",
    "password": "SUPER_SECRET_PASSWORD"
  },
  "nexql_desktop": {
    "schema_version": 1,
    "access_mode": "read",
    "privacy_profile": "hipaa_strict",
    "parameters": {
      "days": "7"
    }
  }
}
