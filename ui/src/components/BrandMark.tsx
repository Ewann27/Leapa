// Brand mark from assets/brand (viewBox 0 0 64 64): arc + arrow + dot.
export function BrandMark({
  size = 20,
  strokeWidth = 8,
  className,
}: {
  size?: number;
  strokeWidth?: number;
  className?: string;
}) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 64 64"
      fill="none"
      className={className}
      aria-hidden="true"
    >
      <path
        d="M50 42C50 8 14 8 14 40"
        stroke="currentColor"
        strokeWidth={strokeWidth}
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <path
        d="M5 33L14 42L23 33"
        stroke="currentColor"
        strokeWidth={strokeWidth}
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <circle cx="50" cy="53" r="5.5" fill="currentColor" />
    </svg>
  );
}

/** Violet rounded tile + white mark (the app/tray icon motif). */
export function BrandTile({ size = 32 }: { size?: number }) {
  return (
    <div
      className="grid shrink-0 place-items-center rounded-[9px] bg-[#8B5CF6] text-white"
      style={{ width: size, height: size }}
    >
      <BrandMark size={Math.round(size * 0.62)} strokeWidth={8} />
    </div>
  );
}
