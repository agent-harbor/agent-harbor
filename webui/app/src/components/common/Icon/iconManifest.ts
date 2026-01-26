export const icon_variants = [
  'arrow-down',
  'close',
  'minus',
  'models',
  'plus',
] as const;

export type IconVariant = (typeof icon_variants)[number];
