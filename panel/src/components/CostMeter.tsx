export function CostMeter({ totalUsd }: { totalUsd: number }): React.JSX.Element {
  return (
    <p className="cost-meter" aria-live="polite" aria-label="Cost this call">
      <span className="cost-label">Cost</span>
      <strong className="cost-value">${totalUsd.toFixed(6)}</strong>
    </p>
  );
}
