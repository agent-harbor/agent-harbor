// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * What renting a server like a tier's VM would cost, from a price catalogue
 * read on {@link PRICED_ON}. specs/Workspace-Cloud-Fit-Monitor.md § Panel,
 * "Rental cost".
 *
 * Two providers, each in the currency it publishes, excluding VAT and taxes:
 *
 * - Hetzner Cloud cost-optimized (Intel/AMD) plans, EU (NBG1, HEL1), in EUR:
 *   https://www.hetzner.com/cloud/cost-optimized . A server is billed hourly
 *   and "will never exceed its monthly price cap"; it is billed until deleted,
 *   even when powered off. Volumes: Hetzner's pages state no per-GB price;
 *   {@link HETZNER_VOLUME_EUR_GB_MONTH} is the rate secondary sources quote.
 * - AWS EC2 on-demand Linux, US East (N. Virginia), in USD:
 *   https://aws.amazon.com/ec2/instance-types/t3/ , and gp3 EBS at
 *   {@link AWS_GP3_USD_GB_MONTH} per GB-month (https://aws.amazon.com/ebs/pricing/).
 *   A stopped instance is not billed; its volume is.
 *
 * Pure: every function takes a tier and numbers and returns data.
 */

/** @typedef {import('./fit.mjs').Tier} Tier */

/** The day the catalogue's prices were read. */
export const PRICED_ON = '2026-12-16';

/** Hours in a billing month, as AWS and Hetzner's caps assume (365 × 24 / 12). */
export const HOURS_PER_MONTH = 730;

/** Bytes per GB (providers state disks in decimal GB) over bytes per GiB. */
const GB_PER_GIB = 2 ** 30 / 1e9;

/**
 * @typedef {{ name: string, vcpu: number, ramGB: number, diskGB: number, hourly: number, monthlyCap: number }} HetznerPlan
 * @typedef {{ name: string, vcpu: number, ramGiB: number, hourly: number }} AwsInstance
 */

/** Hetzner cost-optimized x86 plans, cheapest first (EUR, excl. VAT, incl. IPv4). */
export const HETZNER_PLANS = Object.freeze(
  /** @type {HetznerPlan[]} */ ([
    { name: 'CX23', vcpu: 2, ramGB: 4, diskGB: 40, hourly: 0.0096, monthlyCap: 5.99 },
    { name: 'CX33', vcpu: 4, ramGB: 8, diskGB: 80, hourly: 0.0144, monthlyCap: 8.99 },
    { name: 'CX43', vcpu: 8, ramGB: 16, diskGB: 160, hourly: 0.0264, monthlyCap: 16.49 },
    { name: 'CX53', vcpu: 16, ramGB: 32, diskGB: 320, hourly: 0.0481, monthlyCap: 29.99 },
  ]).map(p => Object.freeze(p)),
);

/** Hetzner Volume, EUR per GB-month (secondary sources; not on Hetzner's pages). */
export const HETZNER_VOLUME_EUR_GB_MONTH = 0.052;

/** Hetzner's smallest Volume, GB. */
export const HETZNER_VOLUME_MIN_GB = 10;

/** AWS EC2 T3 on-demand, Linux, us-east-1 (USD), cheapest first. */
export const AWS_INSTANCES = Object.freeze(
  /** @type {AwsInstance[]} */ ([
    { name: 't3.large', vcpu: 2, ramGiB: 8, hourly: 0.0835 },
    { name: 't3.xlarge', vcpu: 4, ramGiB: 16, hourly: 0.167 },
  ]).map(p => Object.freeze(p)),
);

/** AWS gp3 EBS, USD per GB-month. */
export const AWS_GP3_USD_GB_MONTH = 0.08;

/** The calculator's inputs: bounds and defaults. */
export const RENT_HOURS = Object.freeze({ min: 1, max: 24, default: 8 });
export const RENT_VMS = Object.freeze({ min: 1, max: 100, default: 1 });

/**
 * @typedef {{
 *   hetzner: { plan: HetznerPlan, volumeGB: number } | null,
 *   aws: { instance: AwsInstance, gp3GB: number } | null,
 *   diskGB: number,
 * }} Rental
 */

/**
 * The cheapest listed server at least as large as the tier: as many vCPUs and
 * as much RAM (the plan's RAM figure against the tier's GiB figure, as each
 * is listed), and disk for the tier's GiB in whole GB, from the plan's own
 * disk plus a Volume (Hetzner) or from gp3 (AWS). Null for a provider whose
 * listed plans are all too small.
 *
 * @param {Tier} tier
 * @returns {Rental}
 */
export function rentalFor(tier) {
  const diskGB = Math.ceil(tier.diskGiB * GB_PER_GIB);
  const plan = HETZNER_PLANS.find(p => p.vcpu >= tier.vcpu && p.ramGB >= tier.ramGiB) ?? null;
  const extra = plan ? diskGB - plan.diskGB : 0;
  const instance = AWS_INSTANCES.find(i => i.vcpu >= tier.vcpu && i.ramGiB >= tier.ramGiB) ?? null;
  return {
    hetzner: plan
      ? { plan, volumeGB: extra > 0 ? Math.max(HETZNER_VOLUME_MIN_GB, extra) : 0 }
      : null,
    aws: instance ? { instance, gp3GB: diskGB } : null,
    diskGB,
  };
}

/**
 * @typedef {{ hourly: number, monthly: number, perVm: number }} ProviderEstimate
 *   `hourly`: the list price of the server per hour (plus storage spread over
 *   the hours of use); `perVm` and `monthly` (all VMs) per month.
 * @typedef {{ hoursPerDay: number, hours: number, vms: number, hetzner: ProviderEstimate | null, aws: ProviderEstimate | null }} Estimate
 */

/**
 * @param {unknown} n @param {{ min: number, max: number, default: number }} range
 * @returns {number}
 */
export function clampInput(n, range) {
  const v = typeof n === 'string' && n.trim() !== '' ? Number(n) : n;
  if (typeof v !== 'number' || !Number.isFinite(v)) return range.default;
  return Math.min(range.max, Math.max(range.min, Math.round(v)));
}

/**
 * The monthly cost of `vms` servers used `hoursPerDay` hours a day. The
 * servers are billed for the hours of use (Hetzner up to its monthly cap per
 * server: the server is deleted when idle; AWS: stopped when idle); storage
 * is billed for the whole month.
 *
 * @param {Rental} rental
 * @param {number} hoursPerDay
 * @param {number} vms
 * @returns {Estimate}
 */
export function estimate(rental, hoursPerDay, vms) {
  const h = clampInput(hoursPerDay, RENT_HOURS);
  const n = clampInput(vms, RENT_VMS);
  const hours = (h * HOURS_PER_MONTH) / 24;
  /** @param {number} server @param {number} storage @returns {ProviderEstimate} */
  const of = (server, storage) => ({
    hourly: (server + storage) / hours,
    perVm: server + storage,
    monthly: (server + storage) * n,
  });
  const hz = rental.hetzner;
  const aws = rental.aws;
  return {
    hoursPerDay: h,
    hours,
    vms: n,
    hetzner: hz
      ? of(
          Math.min(hz.plan.hourly * hours, hz.plan.monthlyCap),
          hz.volumeGB * HETZNER_VOLUME_EUR_GB_MONTH,
        )
      : null,
    aws: aws ? of(aws.instance.hourly * hours, aws.gp3GB * AWS_GP3_USD_GB_MONTH) : null,
  };
}

/**
 * A price with its currency sign, to cents (or to 0.1 cent under 1).
 *
 * @param {number} n @param {'EUR' | 'USD'} cur
 */
export function money(n, cur) {
  const sign = cur === 'EUR' ? '€' : '$';
  return `${sign}${n < 1 ? n.toFixed(3) : n.toFixed(2)}`;
}
