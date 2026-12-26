# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Agent Harbor OSS fleet hub on Azure (specs/One-Click-Cloud-Launchers.md,
# "Provider-Specific 1-Click Launchers", section 3).

provider "azurerm" {
  features {}
  # Null reads ARM_SUBSCRIPTION_ID / the Azure CLI's subscription.
  subscription_id = var.subscription_id
}

resource "azurerm_resource_group" "hub" {
  name     = "${var.name}-rg"
  location = var.location
}

resource "azurerm_public_ip" "hub" {
  name                = "${var.name}-ip"
  resource_group_name = azurerm_resource_group.hub.name
  location            = azurerm_resource_group.hub.location
  sku                 = "Standard"
  allocation_method   = "Static"
  ip_version          = "IPv4"
  domain_name_label   = var.dns_label == "" ? null : var.dns_label
}

resource "azurerm_network_security_group" "hub" {
  name                = "${var.name}-nsg"
  resource_group_name = azurerm_resource_group.hub.name
  location            = azurerm_resource_group.hub.location

  security_rule {
    name                       = "ssh"
    priority                   = 100
    direction                  = "Inbound"
    access                     = "Allow"
    protocol                   = "Tcp"
    source_port_range          = "*"
    destination_port_range     = "22"
    source_address_prefixes    = var.ssh_source_ranges
    destination_address_prefix = "*"
  }
  security_rule {
    name                       = "http-acme"
    priority                   = 110
    direction                  = "Inbound"
    access                     = "Allow"
    protocol                   = "Tcp"
    source_port_range          = "*"
    destination_port_range     = "80"
    source_address_prefix      = "*"
    destination_address_prefix = "*"
  }
  security_rule {
    name                       = "https"
    priority                   = 120
    direction                  = "Inbound"
    access                     = "Allow"
    protocol                   = "Tcp"
    source_port_range          = "*"
    destination_port_range     = "443"
    source_address_prefix      = "*"
    destination_address_prefix = "*"
  }
  security_rule {
    name                       = "quic-fleet"
    priority                   = 130
    direction                  = "Inbound"
    access                     = "Allow"
    protocol                   = "Udp"
    source_port_range          = "*"
    destination_port_range     = "9443" # QUIC fleet gateway
    source_address_prefix      = "*"
    destination_address_prefix = "*"
  }
}

resource "azurerm_virtual_network" "hub" {
  name                = "${var.name}-vnet"
  resource_group_name = azurerm_resource_group.hub.name
  location            = azurerm_resource_group.hub.location
  address_space       = ["10.42.0.0/16"]
}

resource "azurerm_subnet" "hub" {
  name                 = "hub"
  resource_group_name  = azurerm_resource_group.hub.name
  virtual_network_name = azurerm_virtual_network.hub.name
  address_prefixes     = ["10.42.0.0/24"]
}

resource "azurerm_network_interface" "hub" {
  name                = "${var.name}-nic"
  resource_group_name = azurerm_resource_group.hub.name
  location            = azurerm_resource_group.hub.location

  ip_configuration {
    name                          = "primary"
    subnet_id                     = azurerm_subnet.hub.id
    private_ip_address_allocation = "Dynamic"
    public_ip_address_id          = azurerm_public_ip.hub.id
  }
}

resource "azurerm_network_interface_security_group_association" "hub" {
  network_interface_id      = azurerm_network_interface.hub.id
  network_security_group_id = azurerm_network_security_group.hub.id
}

# Recovery onto a retained volume (specs/One-Click-Cloud-Launchers.md,
# "Recovering a hub onto a retained data volume"): with existing_data_volume_id
# set the module creates no data volume, attaches the named one, and reads it
# so that the VM's precondition can refuse a disk outside var.location, or a
# zonal disk (the VM is regional, and Azure attaches a zonal disk only to a VM
# in its zone), when it plans, so nothing is created for such a disk. The disk
# may be in another resource group of the subscription, such as the former
# deployment's. A disk still attached to another VM is NOT refused before the
# VM is created: neither azurerm_managed_disk nor azurerm_resources exports a
# disk's attachment state (diskState or managedBy) in the releases the module
# is validated against (its minimum 4.0 and the locked 5.14), so that disk
# fails the data disk attachment after the VM exists, with Azure's error (the
# spec's recovery section says so; reading the state needs another provider,
# such as azapi).
# local.create_data_volume is defined in the locals block before the instance.

data "azurerm_managed_disk" "existing" {
  count               = local.create_data_volume ? 0 : 1
  name                = local.existing_disk.name
  resource_group_name = local.existing_disk.rg
}

# The disk's region. azurerm_managed_disk exports it only in provider releases
# newer than the module's minimum (4.0), so it is read from the generic
# resource listing, which has it in every release the module admits.
data "azurerm_resources" "existing_disk" {
  count               = local.create_data_volume ? 0 : 1
  type                = "Microsoft.Compute/disks"
  name                = local.existing_disk.name
  resource_group_name = local.existing_disk.rg
}

# Adding count moved the disk to index 0. This block records the move, so a
# state written before the input existed keeps the disk.
moved {
  from = azurerm_managed_disk.data
  to   = azurerm_managed_disk.data[0]
}

# The state of the hub. prevent_destroy makes `terraform destroy` refuse; the
# disk is its own resource, so deleting the VM never removes it either.
resource "azurerm_managed_disk" "data" {
  count                = local.create_data_volume ? 1 : 0
  name                 = "${var.name}-data"
  resource_group_name  = azurerm_resource_group.hub.name
  location             = azurerm_resource_group.hub.location
  storage_account_type = "Premium_LRS"
  create_option        = "Empty"
  disk_size_gb         = var.data_disk_size_gb
  tags = {
    agent-harbor = "hub-data"
  }

  lifecycle {
    prevent_destroy = true
  }
}

locals {
  # Whether this module creates the data volume (no existing_data_volume_id).
  create_data_volume = var.existing_data_volume_id == ""
  existing_disk      = local.create_data_volume ? null : regex("(?i)^/subscriptions/[^/]+/resourceGroups/(?P<rg>[^/]+)/providers/Microsoft\\.Compute/disks/(?P<name>[^/]+)$", var.existing_data_volume_id)
  tls_sans           = join(",", concat([azurerm_public_ip.hub.ip_address], var.tls_extra_sans))
  # The disk the VM gets: the one created here, or the named one.
  data_disk_id = local.create_data_volume ? azurerm_managed_disk.data[0].id : var.existing_data_volume_id
}

resource "azurerm_linux_virtual_machine" "hub" {
  name                  = var.name
  resource_group_name   = azurerm_resource_group.hub.name
  location              = azurerm_resource_group.hub.location
  size                  = var.vm_size
  network_interface_ids = [azurerm_network_interface.hub.id]
  source_image_id       = var.image_id

  # Trusted Launch: Secure Boot and a virtual TPM (needs a Gen2 image and size).
  secure_boot_enabled = true
  vtpm_enabled        = true

  # "admin" is reserved by Azure; the first-boot payload's break-glass user
  # (admin) is created in the guest by the bootstrap.
  admin_username                  = "azureuser"
  disable_password_authentication = true

  admin_ssh_key {
    username   = "azureuser"
    public_key = var.ssh_public_key
  }

  os_disk {
    caching              = "ReadWrite"
    storage_account_type = "Premium_LRS"
    disk_size_gb         = 30
  }

  # The first-boot BootstrapPayload (Cloud-VM-Bootstrap-Wire.md), carried as
  # customData (base64). Kept in step with render_launcher_cloud_config() in
  # crates/ah-cloud-bootstrap; the validation test compares the two. ssh_cidr is
  # joined with quote-comma-quote because the template writes ["${ssh_cidr}"]: the
  # result is a JSON array of every range the NSG admits (a validated CIDR cannot
  # contain a quote).
  custom_data = base64encode(templatefile("${path.module}/user-data.yaml.tftpl", {
    vm_id                   = var.name
    ssh_public_key          = var.ssh_public_key
    ssh_cidr                = join("\",\"", var.ssh_source_ranges)
    tls_sans                = local.tls_sans
    tls_mode                = var.tls_mode
    public_domain           = var.public_domain
    acme_email              = var.acme_email
    custom_certificate_file = var.custom_certificate_file
    custom_key_file         = var.custom_key_file
    database_backend        = var.database_backend
  }))

  lifecycle {
    precondition {
      condition     = var.public_domain == "" || var.acme_email != "" || contains(["custom", "internal-ca"], var.tls_mode)
      error_message = "public_domain needs acme_email (NixOS's ACME module refuses to register without one)."
    }
    precondition {
      condition     = (var.custom_certificate_file == "") == (var.custom_key_file == "")
      error_message = "custom_certificate_file and custom_key_file are given together or not at all."
    }
    precondition {
      condition     = local.create_data_volume ? true : (length(data.azurerm_resources.existing_disk[0].resources) == 1 && lower(replace(data.azurerm_resources.existing_disk[0].resources[0].location, " ", "")) == lower(replace(var.location, " ", "")) && length(data.azurerm_managed_disk.existing[0].zones) == 0)
      error_message = "existing_data_volume_id is not a regional disk in location: set location to the disk's region (a zonal disk cannot be attached to this module's regional VM)."
    }
  }
}

resource "azurerm_virtual_machine_data_disk_attachment" "data" {
  managed_disk_id    = local.data_disk_id
  virtual_machine_id = azurerm_linux_virtual_machine.hub.id
  lun                = 0 # /dev/disk/azure/scsi1/lun0 in the guest
  caching            = "ReadWrite"
}
