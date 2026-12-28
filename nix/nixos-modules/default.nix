# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS modules for Agent Harbor
#
# This module index exports all NixOS modules provided by Agent Harbor.
# Import this in your NixOS configuration to use Agent Harbor services.
#
# Example usage:
#
#   imports = [ /path/to/agent-harbor/nix/nixos-modules ];
#
#   # PostgreSQL database (recommended for production)
#   services.agent-harbor.postgresql = {
#     enable = true;
#     pgbouncer.enable = true;
#     backup.enable = true;
#     monitoring.enable = true;
#   };
#
#   # Access Point REST API server
#   services.agent-harbor.access-point = {
#     enable = true;
#     settings = {
#       port = 3000;
#       databaseUrl = "postgresql://agent-harbor@/agent_harbor?host=/run/pgbouncer";
#       deploymentMode = "multi-tenant";
#     };
#   };
#
#   # Admin API for tenant management (M14)
#   services.agent-harbor.admin-api = {
#     enable = true;
#     settings = {
#       port = 3001;
#     };
#     servingSecretsFile = "/run/credentials/agent-harbor-admin.env";
#   };
#
#   # WebUI (Admin Dashboard + Tenant Portal) (M15-M16)
#   services.agent-harbor.webui = {
#     enable = true;
#     settings = {
#       apiBaseUrl = "http://127.0.0.1:3000";
#       adminApiBaseUrl = "http://127.0.0.1:3001";
#     };
#     nginx = {
#       domain = "app.example.com";
#       tls.acmeEmail = "admin@example.com";
#     };
#   };

{
  imports = [
    ./ah-access-point.nix
    ./ah-postgresql.nix
    ./ah-load-balancer.nix
    ./ah-observability.nix
    ./ah-admin-api.nix
    ./ah-breakage-ingest.nix
    ./ah-webui.nix
    ./ah-user-daemon.nix
    ./ah-enrollment-daemon.nix
    ./ah-key-custody.nix
    ./ah-fleet-hub.nix
    ./ah-hub-database.nix
    ./ah-hub-database-router.nix
    ./ah-hub-etcd.nix
    ./agentharborfs-daemon.nix
    ./spire-server.nix
    ./spire-agent.nix
    ./ah-key-revocation-target.nix
  ];
}
