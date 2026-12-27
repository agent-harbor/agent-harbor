# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Plans of terraform/azure with a mock provider (`tofu test`, run by
# ../validate-offline.sh): recovery onto a retained data volume
# (specs/One-Click-Cloud-Launchers.md, "Recovering a hub onto a retained data
# volume"; milestone M8). The provider is mocked because a real plan reads the
# named disk from an Azure subscription; what is tested is the module's own
# logic, with the disk's answers given by the runs below. The module cannot
# read whether the disk is attached (see its main.tf), so there is no
# "attached" run here.
mock_provider "azurerm" {
  mock_resource "azurerm_resource_group" { defaults = { id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/agent-harbor-hub-rg" } }
  mock_resource "azurerm_subnet" { defaults = { id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/agent-harbor-hub-rg/providers/Microsoft.Network/virtualNetworks/v/subnets/hub" } }
  mock_resource "azurerm_public_ip" { defaults = { id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/agent-harbor-hub-rg/providers/Microsoft.Network/publicIPAddresses/ip", ip_address = "198.51.100.7" } }
  mock_resource "azurerm_network_interface" { defaults = { id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/agent-harbor-hub-rg/providers/Microsoft.Network/networkInterfaces/nic" } }
  mock_resource "azurerm_network_security_group" { defaults = { id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/agent-harbor-hub-rg/providers/Microsoft.Network/networkSecurityGroups/nsg" } }
  mock_resource "azurerm_virtual_network" { defaults = { id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/agent-harbor-hub-rg/providers/Microsoft.Network/virtualNetworks/v" } }
  mock_resource "azurerm_linux_virtual_machine" { defaults = { id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/agent-harbor-hub-rg/providers/Microsoft.Compute/virtualMachines/vm" } }
  mock_resource "azurerm_managed_disk" { defaults = { id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/agent-harbor-hub-rg/providers/Microsoft.Compute/disks/new" } }
}
variables {
  ssh_public_key    = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQCtHBsQTqkkP9PbruBAf8fsAtr0MTEXvBTyki6OWP5s5iMYyCr8z/2gklBwKWsOgOYxE4TyYPCKC8/C4ljdwwTOMe0CGKjs534C0/M2UtJuRfRMrq1uk0y3hiw3GN25oi0bkEkrLRJyuPWaffEs6+Zb9pgtsAT8mLRIKTRoYx68TUK+bbycmj+a2F+R+zlKHf/WJJIyUfMTcJIEtCWzhdw4mf/pQrfDx8h2GD+i0e/B3V05fY5C7YEkiOdeiSM9VVuzzj+LVeRVP+r9g5vxdAAgRmTEJJ/61GrN2f0j1pXELKk+OGS1ejroIemN3cm8jLSrJEQUi4vXPzmgO1DSqTD9 test"
  subscription_id   = "00000000-0000-0000-0000-000000000000"
  location          = "westeurope"
  image_id          = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/img/providers/Microsoft.Compute/galleries/g/images/i/versions/1.0.0"
  ssh_source_ranges = ["203.0.113.0/24"]
}
run "fresh" {
  command = plan
  assert {
    condition     = length(azurerm_managed_disk.data) == 1 && length(data.azurerm_managed_disk.existing) == 0
    error_message = "without existing_data_volume_id the module creates its disk and reads no existing disk"
  }
}
run "recover" {
  command = plan
  variables { existing_data_volume_id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/agent-harbor-hub-rg/providers/Microsoft.Compute/disks/agent-harbor-hub-data" }
  override_data {
    target = data.azurerm_managed_disk.existing
    values = { zones = [] }
  }
  override_data {
    target = data.azurerm_resources.existing_disk
    values = { resources = [{ id = "d", name = "agent-harbor-hub-data", resource_group_name = "agent-harbor-hub-rg", type = "Microsoft.Compute/disks", tags = {}, location = "West Europe" }] }
  }
  assert {
    condition     = length(azurerm_managed_disk.data) == 0 && azurerm_virtual_machine_data_disk_attachment.data.managed_disk_id == "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/agent-harbor-hub-rg/providers/Microsoft.Compute/disks/agent-harbor-hub-data"
    error_message = "with existing_data_volume_id the named disk is attached and no disk is created"
  }
}
run "zonal" {
  command = plan
  variables { existing_data_volume_id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/agent-harbor-hub-rg/providers/Microsoft.Compute/disks/agent-harbor-hub-data" }
  override_data {
    target = data.azurerm_managed_disk.existing
    values = { zones = ["1"] }
  }
  override_data {
    target = data.azurerm_resources.existing_disk
    values = { resources = [{ id = "d", name = "agent-harbor-hub-data", resource_group_name = "agent-harbor-hub-rg", type = "Microsoft.Compute/disks", tags = {}, location = "westeurope" }] }
  }
  expect_failures = [azurerm_linux_virtual_machine.hub]
}
run "wrong_region" {
  command = plan
  variables { existing_data_volume_id = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/agent-harbor-hub-rg/providers/Microsoft.Compute/disks/agent-harbor-hub-data" }
  override_data {
    target = data.azurerm_managed_disk.existing
    values = { zones = [] }
  }
  override_data {
    target = data.azurerm_resources.existing_disk
    values = { resources = [{ id = "d", name = "agent-harbor-hub-data", resource_group_name = "agent-harbor-hub-rg", type = "Microsoft.Compute/disks", tags = {}, location = "northeurope" }] }
  }
  expect_failures = [azurerm_linux_virtual_machine.hub]
}
