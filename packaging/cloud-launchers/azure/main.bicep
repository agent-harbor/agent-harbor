// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// Agent Harbor OSS fleet hub on Azure (specs/One-Click-Cloud-Launchers.md,
// "Provider-Specific 1-Click Launchers", section 3). Compiled to
// azuredeploy.json (the file the Deploy to Azure button points at):
//
//   bicep build main.bicep --outfile azuredeploy.json
//
// The validation test (crates/ah-cloud-bootstrap/tests/cloud_launchers_validation.rs)
// checks that azuredeploy.json and this file carry the same first-boot
// document and the same properties, and that the document equals what
// render_launcher_cloud_config() renders.
//
// The data disk is its own resource, attached with deleteOption Detach, so
// deleting the VM never removes it. Deleting the resource group does: delete the
// VM (and its NIC and public IP) instead, and deploy again with
// existingDataVolumeId set to the disk's resource ID to attach the same disk to
// a new VM (specs/One-Click-Cloud-Launchers.md, "Recovering a hub onto a
// retained data volume").

metadata description = 'Agent Harbor OSS fleet hub on Azure: one VM from the Community Gallery image, a static public IP, a network security group (TCP 22 from sshCidr, TCP 80 and 443, UDP 9443) and a retained data disk mounted at /var/lib/ah.'

@description('Region of every resource.')
param location string = resourceGroup().location

@description('VM name; also the prefix of the other resources. Letters, digits, - and _ only.')
@minLength(3)
@maxLength(40)
param vmName string = 'agent-harbor-hub'

@description('VM size. Trusted Launch needs a Gen2 size; the Ampere (ps) sizes need the arm64 image.')
@allowed([
  'Standard_B2s_v2'
  'Standard_D2s_v5'
  'Standard_D4s_v5'
  'Standard_D2ps_v5'
  'Standard_D4ps_v5'
])
param vmSize string = 'Standard_B2s_v2'

@description('Community Gallery image version. Use the AgentHarborOssHub-arm64 definition with an Ampere (ps) size.')
param imageId string = '/CommunityGalleries/agent-harbor-images/Images/AgentHarborOssHub/Versions/latest'

@description('OS account the SSH key is installed for (password login is off). Not "admin" or another name Azure reserves.')
@minLength(1)
@maxLength(32)
param adminUser string = 'azureuser'

@description('OpenSSH public key for break-glass access (account adminUser; password login is off).')
@minLength(20)
@maxLength(1024)
param adminSshPublicKey string

@description('CIDR range SSH (TCP 22) is open to. There is deliberately no default.')
@minLength(9)
@maxLength(43)
param sshCidr string

@description('Size of the Premium_LRS data disk mounted at /var/lib/ah.')
@minValue(20)
@maxValue(32767)
param dataDiskSizeGB int = 100

@description('Recovery only: the resource ID of a retained, detached data disk (the dataDiskId output of the former deployment) to attach instead of creating one. It must be a regional (not zonal), detached (Unattached) disk in location; the deployment checks before the VM is created. Leave empty to create a disk.')
@maxLength(512)
param existingDataVolumeId string = ''

@description('Optional Azure DNS label: <label>.<region>.cloudapp.azure.com points at the hub.')
@maxLength(63)
param dnsLabel string = ''

@description('TLS mode (AH_TLS_MODE).')
@allowed([
  'auto'
  'acme'
  'internal-ca'
  'custom'
])
param tlsMode string = 'auto'

@description('AH_PUBLIC_DOMAIN. Must resolve to the public IP for ACME to issue.')
@maxLength(253)
param publicDomain string = ''

@description('AH_ACME_EMAIL. Required whenever publicDomain is set and tlsMode is not custom.')
@maxLength(254)
param acmeEmail string = ''

@description('Comma-separated extra addresses and names the internal-CA certificate covers (AH_TLS_SANS after the public IP).')
@maxLength(512)
param tlsExtraSans string = ''

@description('Absolute path of an operator certificate chain on the hub (custom mode).')
@maxLength(255)
param customCertificateFile string = ''

@description('Absolute path of the operator private key on the hub (custom mode).')
@maxLength(255)
param customKeyFile string = ''

@description('AH_DATABASE_BACKEND: the hub\'s database, sqlite or postgresql. PostgreSQL needs an instance with at least 8 GiB of RAM (the default settings); on a smaller instance the boot-time selection refuses PostgreSQL and the hub does not start (the refusal is on the serial console).')
@allowed([
  'sqlite'
  'postgresql'
])
param databaseBackend string = 'sqlite'

// Bicep has no pattern constraint, so every value that reaches the first-boot
// document is checked against a denylist of the characters that could break
// out of the YAML scalar or inject a line or variable into an environment
// file (render_launcher_cloud_config's restricted charsets are allowlists; the
// Terraform modules use those). A rejected value fails the deployment while
// the template is evaluated: `if` evaluates only the branch taken, and int()
// of a non-number is an evaluation error (the expression is repeated, not
// shared through a variable, so that it is never evaluated on the good path).
var unsafeChars = [
  '\n'
  '\r'
  '\t'
  '\''
  '"'
  '\\'
  '$'
  '`'
  '{'
  '}'
  '#'
  '='
  ';'
  '&'
  '|'
  '<'
  '>'
  '*'
  '!'
  '%'
  '^'
  '~'
  '?'
  '@@'
]
var unsafeCharsWithSpace = concat(unsafeChars, [
  ' '
])
// An OpenSSH key's base64 may end in '=' padding (ECDSA keys do), and '=' is
// harmless inside the JSON scalar the key lands in, so the key alone may carry it.
var unsafeCharsForKey = filter(unsafeChars, c => c != '=')
var safeVmName = length(split(vmName, unsafeCharsWithSpace)) == 1 ? vmName : string(int('launcher-input-rejected'))
var safeSshKey = length(split(adminSshPublicKey, unsafeCharsForKey)) == 1 ? adminSshPublicKey : string(int('launcher-input-rejected'))
var safeSshCidr = length(split(sshCidr, unsafeCharsWithSpace)) == 1 ? sshCidr : string(int('launcher-input-rejected'))
var safePublicDomain = length(split(publicDomain, unsafeCharsWithSpace)) == 1 ? publicDomain : string(int('launcher-input-rejected'))
var safeAcmeEmail = length(split(acmeEmail, unsafeCharsWithSpace)) == 1 ? acmeEmail : string(int('launcher-input-rejected'))
var safeExtraSans = length(split(tlsExtraSans, unsafeCharsWithSpace)) == 1 ? tlsExtraSans : string(int('launcher-input-rejected'))
var safeCertFile = length(split(customCertificateFile, unsafeCharsWithSpace)) == 1 ? customCertificateFile : string(int('launcher-input-rejected'))
var safeKeyFile = length(split(customKeyFile, unsafeCharsWithSpace)) == 1 ? customKeyFile : string(int('launcher-input-rejected'))
// The module refuses an ACME domain without an email and a lone certificate
// or key; so does the launcher, before a VM exists.
var tlsCoherent = (empty(publicDomain) || !empty(acmeEmail) || tlsMode == 'custom' || tlsMode == 'internal-ca') && (empty(customCertificateFile) == empty(customKeyFile))
var checkedTlsMode = tlsCoherent ? tlsMode : string(int('launcher-input-rejected'))
// databaseBackend is an @allowed value, which ARM enforces before deployment;
// the check repeats it where the value enters the document, as the others do.
var checkedDatabaseBackend = (databaseBackend == 'sqlite' || databaseBackend == 'postgresql') ? databaseBackend : string(int('launcher-input-rejected'))

var publicIpName = '${vmName}-ip'
var nsgName = '${vmName}-nsg'
var vnetName = '${vmName}-vnet'
var nicName = '${vmName}-nic'
var dataDiskName = '${vmName}-data'

// Recovery onto a retained disk: no disk is created, and the VM attaches the
// named one once its region has been checked. The disk may be in another
// resource group of the subscription, such as the former deployment's.
var createDataDisk = empty(existingDataVolumeId)

// The first-boot document: kept in step with render_launcher_cloud_config() in
// crates/ah-cloud-bootstrap. The @@NAME@@ placeholders are replaced below.
var cloudConfigTemplate = '''
#cloud-config
write_files:
  - path: /var/lib/ah/bootstrap.json
    permissions: "0600"
    owner: root:root
    content: '{"schema_version":1,"vm_id":"@@VM_ID@@","tenant_id":"self-hosted","project_id":"default","creator":{"ssh_authorized_key":"@@SSH_KEY@@","ssh_from_cidrs":["@@SSH_CIDR@@"],"ssh_user":"admin","purpose":"operator break-glass administration of a self-hosted hub"},"enrollment":{"server_url":"https://127.0.0.1","fleet_url":"https://127.0.0.1:9443","server_spiffe_id":"spiffe://agent-harbor.local/ah/serve","server_tls_pin_sha256":"","method":"iid_azure"}}'
  - path: /etc/ah/hub-tls.env
    permissions: "0600"
    owner: root:root
    content: |
      AH_TLS_SANS=@@TLS_SANS@@
  - path: /etc/ah/hub-launcher.env
    permissions: "0644"
    owner: root:root
    content: |
      AH_TLS_MODE=@@TLS_MODE@@
      AH_PUBLIC_DOMAIN=@@PUBLIC_DOMAIN@@
      AH_ACME_EMAIL=@@ACME_EMAIL@@
      AH_TLS_CUSTOM_CERT_FILE=@@CUSTOM_CERT_FILE@@
      AH_TLS_CUSTOM_KEY_FILE=@@CUSTOM_KEY_FILE@@
      AH_DATABASE_BACKEND=@@DATABASE_BACKEND@@
fs_setup:
  - label: ah-data
    filesystem: ext4
    device: /dev/disk/azure/scsi1/lun0
    partition: any
'''

resource publicIp 'Microsoft.Network/publicIPAddresses@2023-11-01' = {
  name: publicIpName
  location: location
  sku: {
    name: 'Standard'
  }
  properties: {
    publicIPAllocationMethod: 'Static'
    publicIPAddressVersion: 'IPv4'
    dnsSettings: empty(dnsLabel) ? null : {
      domainNameLabel: dnsLabel
    }
  }
}

resource nsg 'Microsoft.Network/networkSecurityGroups@2023-11-01' = {
  name: nsgName
  location: location
  properties: {
    securityRules: [
      {
        name: 'ssh'
        properties: {
          priority: 100
          direction: 'Inbound'
          access: 'Allow'
          protocol: 'Tcp'
          sourcePortRange: '*'
          destinationPortRange: '22'
          sourceAddressPrefix: sshCidr
          destinationAddressPrefix: '*'
        }
      }
      {
        name: 'http-acme'
        properties: {
          priority: 110
          direction: 'Inbound'
          access: 'Allow'
          protocol: 'Tcp'
          sourcePortRange: '*'
          destinationPortRange: '80'
          sourceAddressPrefix: '*'
          destinationAddressPrefix: '*'
        }
      }
      {
        name: 'https'
        properties: {
          priority: 120
          direction: 'Inbound'
          access: 'Allow'
          protocol: 'Tcp'
          sourcePortRange: '*'
          destinationPortRange: '443'
          sourceAddressPrefix: '*'
          destinationAddressPrefix: '*'
        }
      }
      {
        name: 'quic-fleet'
        properties: {
          priority: 130
          direction: 'Inbound'
          access: 'Allow'
          protocol: 'Udp'
          sourcePortRange: '*'
          destinationPortRange: '9443'
          sourceAddressPrefix: '*'
          destinationAddressPrefix: '*'
        }
      }
    ]
  }
}

resource vnet 'Microsoft.Network/virtualNetworks@2023-11-01' = {
  name: vnetName
  location: location
  properties: {
    addressSpace: {
      addressPrefixes: [
        '10.42.0.0/16'
      ]
    }
    subnets: [
      {
        name: 'hub'
        properties: {
          addressPrefix: '10.42.0.0/24'
        }
      }
    ]
  }
}

resource nic 'Microsoft.Network/networkInterfaces@2023-11-01' = {
  name: nicName
  location: location
  properties: {
    networkSecurityGroup: {
      id: nsg.id
    }
    ipConfigurations: [
      {
        name: 'primary'
        properties: {
          privateIPAllocationMethod: 'Dynamic'
          subnet: {
            id: '${vnet.id}/subnets/hub'
          }
          publicIPAddress: {
            id: publicIp.id
          }
        }
      }
    ]
  }
}

// The state of the hub, a Premium_LRS managed disk of its own so that deleting
// the VM never removes it (the VM attaches it with deleteOption Detach).
resource dataDisk 'Microsoft.Compute/disks@2023-10-02' = if (createDataDisk) {
  name: dataDiskName
  location: location
  sku: {
    name: 'Premium_LRS'
  }
  tags: {
    'agent-harbor': 'hub-data'
  }
  properties: {
    creationData: {
      createOption: 'Empty'
    }
    diskSizeGB: dataDiskSizeGB
  }
}

// The disk existingDataVolumeId names, read where the VM's properties are
// evaluated: a disk of another region, a zonal disk (the VM is regional, and
// Azure attaches a zonal disk only to a VM in its zone) or a disk whose
// diskState is not Unattached (attached to a VM, or reserved by a deallocated
// one) fails the VM's deployment before the VM is created (the same int()
// refusal as the input checks above). A missing disk fails the read the same
// way. The VM is deployed last, so the network resources it depends on (public
// IP, security group, network, NIC) already exist when it fails; a corrected
// deployment of the same name updates them in place.
resource existingDataDisk 'Microsoft.Compute/disks@2023-10-02' existing = if (!createDataDisk) {
  name: last(split(existingDataVolumeId, '/'))
  scope: resourceGroup(split(existingDataVolumeId, '/')[2], split(existingDataVolumeId, '/')[4])
}

resource vm 'Microsoft.Compute/virtualMachines@2024-03-01' = {
  name: vmName
  location: location
  properties: {
    hardwareProfile: {
      vmSize: vmSize
    }
    // Trusted Launch: Secure Boot and a virtual TPM.
    securityProfile: {
      securityType: 'TrustedLaunch'
      uefiSettings: {
        secureBootEnabled: true
        vTpmEnabled: true
      }
    }
    storageProfile: {
      imageReference: {
        communityGalleryImageId: imageId
      }
      osDisk: {
        createOption: 'FromImage'
        diskSizeGB: 30
        deleteOption: 'Delete'
        managedDisk: {
          storageAccountType: 'Premium_LRS'
        }
      }
      dataDisks: [
        {
          lun: 0
          createOption: 'Attach'
          deleteOption: 'Detach'
          caching: 'ReadWrite'
          managedDisk: {
            id: createDataDisk ? dataDisk.id : ((toLower(replace(existingDataDisk.?location ?? '', ' ', '')) == toLower(replace(location, ' ', '')) && empty(existingDataDisk.?zones ?? []) && (existingDataDisk.?properties.?diskState ?? '') == 'Unattached') ? existingDataVolumeId : string(int('launcher-input-rejected')))
          }
        }
      ]
    }
    osProfile: {
      computerName: take(vmName, 15)
      // "admin" is reserved by Azure; the first-boot payload's break-glass
      // user (admin) is created in the guest by the bootstrap.
      adminUsername: adminUser
      // customData: the cloud-config document, base64 (Azure's carrier).
      customData: base64(replace(replace(replace(replace(replace(replace(replace(replace(replace(replace(cloudConfigTemplate, '@@VM_ID@@', safeVmName), '@@SSH_KEY@@', safeSshKey), '@@SSH_CIDR@@', safeSshCidr), '@@TLS_SANS@@', empty(tlsExtraSans) ? publicIp.properties.ipAddress : '${publicIp.properties.ipAddress},${safeExtraSans}'), '@@TLS_MODE@@', checkedTlsMode), '@@PUBLIC_DOMAIN@@', safePublicDomain), '@@ACME_EMAIL@@', safeAcmeEmail), '@@CUSTOM_CERT_FILE@@', safeCertFile), '@@CUSTOM_KEY_FILE@@', safeKeyFile), '@@DATABASE_BACKEND@@', checkedDatabaseBackend))
      linuxConfiguration: {
        disablePasswordAuthentication: true
        provisionVMAgent: true
        ssh: {
          publicKeys: [
            {
              path: '/home/${adminUser}/.ssh/authorized_keys'
              keyData: safeSshKey
            }
          ]
        }
      }
    }
    networkProfile: {
      networkInterfaces: [
        {
          id: nic.id
          properties: {
            deleteOption: 'Delete'
          }
        }
      ]
    }
  }
}

output publicIpAddress string = publicIp.properties.ipAddress
output hubUrl string = 'https://${publicIp.properties.ipAddress}'
output fqdn string = empty(dnsLabel) ? '' : publicIp.properties.dnsSettings.fqdn
output dataDiskId string = createDataDisk ? dataDisk.id : existingDataVolumeId
