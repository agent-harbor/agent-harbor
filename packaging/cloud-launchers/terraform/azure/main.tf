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

# The state of the hub. prevent_destroy makes `terraform destroy` refuse; the
# disk is its own resource, so deleting the VM never removes it either.
resource "azurerm_managed_disk" "data" {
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
  tls_sans = join(",", concat([azurerm_public_ip.hub.ip_address], var.tls_extra_sans))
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
  }
}

resource "azurerm_virtual_machine_data_disk_attachment" "data" {
  managed_disk_id    = azurerm_managed_disk.data.id
  virtual_machine_id = azurerm_linux_virtual_machine.hub.id
  lun                = 0 # /dev/disk/azure/scsi1/lun0 in the guest
  caching            = "ReadWrite"
}
