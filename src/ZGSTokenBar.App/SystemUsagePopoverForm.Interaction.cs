using System.Drawing.Drawing2D;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed partial class SystemUsagePopoverForm
{
    internal bool SelectActivityGrainAtLogicalPoint(PointF logicalPoint)
    {
        if (_content?.LiveRates != true || !_grainToggleBounds.Contains(logicalPoint)) return false;
        var next = logicalPoint.X < _grainToggleBounds.Left + _grainToggleBounds.Width / 2f
            ? TokenActivityGrain.Daily
            : TokenActivityGrain.Weekly;
        if (EffectiveActivityGrain == next && _grainOverride == next) return true;
        _grainOverride = next;
        ActivityGrainChanged?.Invoke(this, next);
        UpdateHoverAtLogicalPoint(logicalPoint);
        Invalidate();
        return true;
    }

    internal bool SelectBreakdownPeriodAtLogicalPoint(PointF logicalPoint)
    {
        if (!HasProviderBreakdown || !_breakdownPeriodBounds.Contains(logicalPoint)) return false;
        var slot = Math.Clamp((int)((logicalPoint.X - _breakdownPeriodBounds.Left) / (_breakdownPeriodBounds.Width / 4f)), 0, 3);
        var next = (TokenBreakdownPeriod)slot;
        if (_breakdownPeriod == next) return true;
        _breakdownPeriod = next;
        BreakdownPeriodChanged?.Invoke(this, next);
        SyncDynamicPopoverSize();
        RebuildBreakdownHitTargets();
        UpdateHoverAtLogicalPoint(logicalPoint);
        Invalidate();
        return true;
    }

    internal bool SelectProviderScopeAtLogicalPoint(PointF logicalPoint)
    {
        if (_content?.LiveRates != true) return false;
        if (_selectedProviderId is not null && _backToAllBounds.Width > 0 && _backToAllBounds.Contains(logicalPoint))
        {
            ApplyProviderScope(null, logicalPoint);
            return true;
        }
        foreach (var pill in _scopePillTargets)
        {
            if (!pill.Bounds.Contains(logicalPoint)) continue;
            var next = pill.ProviderId is not null && string.Equals(_selectedProviderId, pill.ProviderId, StringComparison.Ordinal)
                ? null
                : pill.ProviderId;
            ApplyProviderScope(next, logicalPoint);
            return true;
        }
        return false;
    }

    private bool BeginScopePillInteraction(PointF logicalPoint)
    {
        if (_content?.LiveRates != true) return false;
        if (_selectedProviderId is not null && _backToAllBounds.Width > 0 && _backToAllBounds.Contains(logicalPoint))
        {
            ApplyProviderScope(null, logicalPoint);
            return true;
        }
        foreach (var pill in _scopePillTargets)
        {
            if (!pill.Bounds.Contains(logicalPoint)) continue;
            // "All" stays permanently pinned first; clicking it selects immediately without drag.
            if (pill.ProviderId is null || _scopePillTargets.Count < 3)
            {
                SelectProviderScopeAtLogicalPoint(logicalPoint);
                return true;
            }
            _dragCandidateProviderId = pill.ProviderId;
            _dragOriginX = logicalPoint.X;
            _dragActive = false;
            _dragOriginalOrder = [.. _providerOrder];
            return true;
        }
        return false;
    }

    private bool UpdateScopePillDrag(PointF logicalPoint, bool leftButtonDown)
    {
        if (_dragCandidateProviderId is not { } dragId) return false;
        if (!leftButtonDown)
        {
            CompleteScopePillInteraction(logicalPoint);
            return true;
        }
        if (!_dragActive && Math.Abs(logicalPoint.X - _dragOriginX) >= ScopePillDragThreshold)
        {
            _dragActive = true;
            if (IsHandleCreated) Capture = true;
            if (Cursor != Cursors.SizeWE) Cursor = Cursors.SizeWE;
            _hoverHeatmapLabel = null;
            _hoverBreakdownLabel = null;
            _hoverRateBreakdownLabel = null;
            ClearModelHover();
        }
        if (_dragActive)
        {
            _hoverLogicalPoint = logicalPoint;
            var targetIdx = ComputeDragTargetProviderIndex(dragId, logicalPoint.X);
            MoveProviderInOrder(dragId, targetIdx);
            Invalidate();
        }
        return true;
    }

    private void CompleteScopePillInteraction(PointF logicalPoint)
    {
        if (_dragCandidateProviderId is null) return;
        var wasDragging = _dragActive;
        var original = _dragOriginalOrder;
        _dragCandidateProviderId = null;
        _dragActive = false;
        _dragOriginalOrder = null;
        if (Capture) Capture = false;
        if (wasDragging)
        {
            if (original is null || !original.SequenceEqual(_providerOrder, StringComparer.Ordinal))
                ProviderOrderChanged?.Invoke(this, [.. _providerOrder]);
            UpdateHoverAtLogicalPoint(logicalPoint);
            Invalidate();
            return;
        }
        SelectProviderScopeAtLogicalPoint(logicalPoint);
    }

    private void ApplyProviderScope(string? nextProviderId, PointF? pointer)
    {
        var normalized = UsagePopoverPreferences.NormalizeSelectedProvider(nextProviderId);
        var target = normalized.Length == 0 ? null : normalized;
        var preferenceChanged = !string.Equals(_preferredProviderId, target, StringComparison.Ordinal);
        var activeChanged = !string.Equals(_selectedProviderId, target, StringComparison.Ordinal);
        if (!preferenceChanged && !activeChanged) return;
        _preferredProviderId = target;
        _selectedProviderId = target;
        if (preferenceChanged) SelectedProviderChanged?.Invoke(this, target);
        _hasModelFilter = false;
        _selectedModelFilter = null;
        _sessionScrollIndex = 0;
        _sessionWheelRemainder = 0;
        ClearModelHover();
        SyncDynamicPopoverSize();
        RebuildSessions();
        RebuildBreakdownHitTargets();
        RebuildRateBreakdownBarHitTargets();
        UpdateHoverAtLogicalPoint(pointer);
        Invalidate();
    }

    internal bool SelectModelFilterAtLogicalPoint(PointF logicalPoint)
    {
        if (_content?.LiveRates != true || !_sessionsVisible || _modelChipTargets.Count == 0) return false;
        foreach (var chip in _modelChipTargets)
        {
            if (!chip.Bounds.Contains(logicalPoint)) continue;
            if (chip.IsOverflow)
            {
                if (!_hasModelFilter) return false;
                _hasModelFilter = false;
                _selectedModelFilter = null;
            }
            else if (_hasModelFilter && MatchesModelKey(_selectedModelFilter, chip.ModelKey))
            {
                _hasModelFilter = false;
                _selectedModelFilter = null;
            }
            else
            {
                _hasModelFilter = true;
                _selectedModelFilter = chip.ModelKey;
            }
            _sessionScrollIndex = 0;
            _sessionWheelRemainder = 0;
            RebuildDisplayedSessions();
            UpdateHoverAtLogicalPoint(logicalPoint);
            Invalidate();
            return true;
        }
        return false;
    }

    internal bool ScrollSessionsByWheelDelta(int wheelDelta, PointF? logicalPoint = null)
    {
        if (_content?.LiveRates != true || !_sessionsVisible || _sessionMaxScroll <= 0 || wheelDelta == 0)
            return false;
        if (logicalPoint is { } pt && _sessionsPanelBounds.Width > 0 && !_sessionsPanelBounds.Contains(pt))
            return false;

        if ((_sessionWheelRemainder > 0 && wheelDelta < 0) || (_sessionWheelRemainder < 0 && wheelDelta > 0))
            _sessionWheelRemainder = 0;

        _sessionWheelRemainder += wheelDelta;
        var stepRows = _sessionWheelRemainder / WheelDeltaPerSessionRow;
        if (stepRows == 0) return true;
        _sessionWheelRemainder -= stepRows * WheelDeltaPerSessionRow;

        var next = Math.Clamp(_sessionScrollIndex - stepRows, 0, _sessionMaxScroll);
        if (next == _sessionScrollIndex)
        {
            _sessionWheelRemainder = 0;
            return false;
        }

        _sessionScrollIndex = next;
        _sessionVisibleCount = Math.Min(Math.Max(0, _displayedSessions.Length - _sessionScrollIndex), _sessionVisibleCapacity);
        ClearModelHover();
        Invalidate();
        return true;
    }

    internal bool SetSessionScrollIndexForAcceptance(int index)
    {
        if (_content?.LiveRates != true || !_sessionsVisible || _sessionMaxScroll <= 0) return false;
        var next = Math.Clamp(index, 0, _sessionMaxScroll);
        if (next == _sessionScrollIndex) return false;
        _sessionScrollIndex = next;
        _sessionWheelRemainder = 0;
        _sessionVisibleCount = Math.Min(Math.Max(0, _displayedSessions.Length - _sessionScrollIndex), _sessionVisibleCapacity);
        Invalidate();
        return true;
    }

    private bool BeginScrollbarInteraction(PointF logicalPoint)
    {
        if (_content?.LiveRates != true || !_sessionsVisible || _sessionMaxScroll <= 0
            || _scrollbarHitBounds.Width <= 0 || !_scrollbarHitBounds.Contains(logicalPoint))
        {
            return false;
        }

        if (logicalPoint.Y >= _scrollbarThumbBounds.Top - 2f && logicalPoint.Y <= _scrollbarThumbBounds.Bottom + 2f)
        {
            _scrollbarDragging = true;
            _scrollbarDragOffsetY = logicalPoint.Y - _scrollbarThumbBounds.Top;
            if (IsHandleCreated) Capture = true;
            _hoverHeatmapLabel = null;
            _hoverBreakdownLabel = null;
            _hoverRateBreakdownLabel = null;
            ClearModelHover();
            Invalidate();
            return true;
        }

        var pageStep = Math.Max(1, _sessionVisibleCapacity - 1);
        var next = logicalPoint.Y < _scrollbarThumbBounds.Top
            ? Math.Max(0, _sessionScrollIndex - pageStep)
            : Math.Min(_sessionMaxScroll, _sessionScrollIndex + pageStep);
        if (next != _sessionScrollIndex)
        {
            _sessionScrollIndex = next;
            _sessionWheelRemainder = 0;
            _sessionVisibleCount = Math.Min(Math.Max(0, _displayedSessions.Length - _sessionScrollIndex), _sessionVisibleCapacity);
            Invalidate();
        }
        return true;
    }

    private bool UpdateScrollbarDrag(PointF logicalPoint, bool leftButtonDown)
    {
        if (!_scrollbarDragging) return false;
        if (!leftButtonDown)
        {
            CompleteScrollbarInteraction(logicalPoint);
            return true;
        }

        var travel = Math.Max(1f, _scrollbarTrackBounds.Height - _scrollbarThumbBounds.Height);
        var fraction = Math.Clamp((logicalPoint.Y - _scrollbarDragOffsetY - _scrollbarTrackBounds.Top) / travel, 0f, 1f);
        var next = Math.Clamp((int)Math.Round(fraction * _sessionMaxScroll), 0, _sessionMaxScroll);
        if (next != _sessionScrollIndex)
        {
            _sessionScrollIndex = next;
            _sessionWheelRemainder = 0;
            _sessionVisibleCount = Math.Min(Math.Max(0, _displayedSessions.Length - _sessionScrollIndex), _sessionVisibleCapacity);
            Invalidate();
        }
        return true;
    }

    private void CompleteScrollbarInteraction(PointF logicalPoint)
    {
        if (!_scrollbarDragging) return;
        _scrollbarDragging = false;
        if (Capture) Capture = false;
        UpdateHoverAtLogicalPoint(logicalPoint);
        Invalidate();
    }

    internal bool SimulateScrollbarDragForAcceptance(PointF down, PointF move, PointF up)
    {
        if (!BeginScrollbarInteraction(down)) return false;
        if (!_scrollbarDragging) return true;
        UpdateScrollbarDrag(move, leftButtonDown: true);
        CompleteScrollbarInteraction(up);
        return true;
    }

    private void SyncDynamicPopoverSize()
    {
        if (_content?.LiveRates != true) return;
        var nextHeight = LiveRateBodyHeight + EffectiveTokenSectionHeight;
        if (nextHeight == _logicalBodyHeight) return;
        _logicalBodyHeight = nextHeight;
        ClampSessionScroll();
        if (!IsHandleCreated) return;
        var nextWindowHeight = Scale(_logicalBodyHeight + LogicalTailSize);
        var deltaY = nextWindowHeight - ClientSize.Height;
        var nextSize = new Size(Scale(_logicalBodyWidth), nextWindowHeight);
        ClientSize = nextSize;
        if (TailSide == PopoverTailSide.Bottom)
        {
            RestingLocation = new Point(RestingLocation.X, RestingLocation.Y - deltaY);
            if (Visible && !IsEntering && !IsClosing)
            {
                if (!TaskbarPlacement.ShowAt(Handle, RestingLocation, nextSize))
                    Location = RestingLocation;
            }
        }
        else if (Visible && !IsEntering && !IsClosing)
        {
            if (!TaskbarPlacement.ShowAt(Handle, RestingLocation, nextSize))
                Location = RestingLocation;
        }
        UpdateWindowRegion();
    }

    internal void UpdateHoverAtLogicalPoint(PointF? logicalPoint)
    {
        _hoverLogicalPoint = logicalPoint;
        var nextScrollbarHover = _content?.LiveRates == true
            && _sessionMaxScroll > 0
            && logicalPoint is { } scrollPt
            && _scrollbarHitBounds.Width > 0
            && _scrollbarHitBounds.Contains(scrollPt);
        var overInteractive = logicalPoint is { } pt
            && (_grainToggleBounds.Contains(pt)
                || (HasProviderBreakdown && _breakdownPeriodBounds.Contains(pt))
                || _scopePillTargets.Any(pill => pill.Bounds.Contains(pt))
                || (_selectedProviderId is not null && _backToAllBounds.Width > 0 && _backToAllBounds.Contains(pt))
                || _modelChipTargets.Any(chip => (!chip.IsOverflow || _hasModelFilter) && chip.Bounds.Contains(pt))
                || nextScrollbarHover);
        var cursor = _dragActive ? Cursors.SizeWE : (overInteractive ? Cursors.Hand : Cursors.Default);
        if (Cursor != cursor) Cursor = cursor;

        string? nextLabel = null;
        var nextBounds = RectangleF.Empty;
        string? nextBreakdownLabel = null;
        var nextBreakdownBounds = RectangleF.Empty;
        var nextBreakdownAccent = RecordedAccent;
        string? nextRateBreakdownLabel = null;
        var nextRateBreakdownBounds = RectangleF.Empty;
        var nextRateBreakdownAccent = RecordedAccent;
        if (_content?.LiveRates == true && logicalPoint is { } point)
        {
            if (EffectiveActivityView() is { } activity)
            {
                var effective = activity with { Grain = EffectiveActivityGrain };
                if (_heatmapBounds.Width > 0
                    && UiPaint.TryHitActivityHeatmap(_heatmapBounds, effective, point, _text.IsChinese, out var label, out var hitWeek, out var hitDay, out var hitBounds))
                {
                    nextLabel = EnrichHeatmapTooltip(label, hitWeek, hitDay, effective);
                    nextBounds = hitBounds;
                }
            }

            if (nextLabel is null && HasProviderBreakdown)
            {
                foreach (var target in _breakdownHitTargets)
                {
                    if (!target.Bounds.Contains(point)) continue;
                    nextBreakdownLabel = target.Label;
                    nextBreakdownBounds = target.Bounds;
                    nextBreakdownAccent = target.Accent;
                    break;
                }
            }

            if (nextLabel is null && nextBreakdownLabel is null)
            {
                foreach (var target in _rateBreakdownHitTargets)
                {
                    if (!target.Bounds.Contains(point)) continue;
                    nextRateBreakdownLabel = target.Label;
                    nextRateBreakdownBounds = target.Bounds;
                    nextRateBreakdownAccent = target.Accent;
                    break;
                }
            }

        }
        _modelHoverPoint = nextLabel is null && nextBreakdownLabel is null && nextRateBreakdownLabel is null
            ? logicalPoint : null;
        var nextModelHover = ResolveModelHover(_modelHoverPoint);
        if (!string.Equals(_hoverHeatmapLabel, nextLabel, StringComparison.Ordinal)
            || _hoverHeatmapTargetBounds != nextBounds
            || !string.Equals(_hoverBreakdownLabel, nextBreakdownLabel, StringComparison.Ordinal)
            || _hoverBreakdownTargetBounds != nextBreakdownBounds
            || _hoverBreakdownAccent != nextBreakdownAccent
            || !string.Equals(_hoverRateBreakdownLabel, nextRateBreakdownLabel, StringComparison.Ordinal)
            || _hoverRateBreakdownTargetBounds != nextRateBreakdownBounds
            || _hoverRateBreakdownAccent != nextRateBreakdownAccent
            || _modelHover != nextModelHover
            || _scrollbarHover != nextScrollbarHover)
        {
            _hoverHeatmapLabel = nextLabel;
            _hoverHeatmapTargetBounds = nextBounds;
            _hoverBreakdownLabel = nextBreakdownLabel;
            _hoverBreakdownTargetBounds = nextBreakdownBounds;
            _hoverBreakdownAccent = nextBreakdownAccent;
            _hoverRateBreakdownLabel = nextRateBreakdownLabel;
            _hoverRateBreakdownTargetBounds = nextRateBreakdownBounds;
            _hoverRateBreakdownAccent = nextRateBreakdownAccent;
            _modelHover = nextModelHover;
            _scrollbarHover = nextScrollbarHover;
            Invalidate();
        }
    }

    private string EnrichHeatmapTooltip(string baseLabel, int hitWeek, int hitDay, TokenActivityView effective)
    {
        if (_selectedProviderId is { } id)
            return $"{ProviderDisplayName(id)} · {baseLabel}";
        if (effective.Grain == TokenActivityGrain.Daily
            && hitWeek >= 0 && hitDay >= 0
            && _content?.Aggregated?.DailyProviderShares is { Count: > 0 } dailyShares)
        {
            var date = effective.StartMonday.AddDays(hitWeek * 7 + hitDay);
            if (dailyShares.TryGetValue(date, out var shares) && shares.Count >= 2)
            {
                var split = string.Join(" · ", shares.Take(3).Select(s => $"{s.DisplayName} {NativeText.FormatTokenCount(s.Tokens)}"));
                return $"{baseLabel} ({split})";
            }
        }
        return baseLabel;
    }

    protected override void OnMouseWheel(MouseEventArgs e)
    {
        base.OnMouseWheel(e);
        if (e.Delta == 0) return;
        ScrollSessionsByWheelDelta(e.Delta, new PointF(e.X / UiScale, e.Y / UiScale));
    }

    protected override void OnMouseDown(MouseEventArgs e)
    {
        base.OnMouseDown(e);
        if (e.Button != MouseButtons.Left) return;
        var point = new PointF(e.X / UiScale, e.Y / UiScale);
        if (!SelectActivityGrainAtLogicalPoint(point)
            && !SelectBreakdownPeriodAtLogicalPoint(point)
            && !SelectModelFilterAtLogicalPoint(point)
            && !BeginScrollbarInteraction(point))
        {
            BeginScopePillInteraction(point);
        }
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        var point = new PointF(e.X / UiScale, e.Y / UiScale);
        if (UpdateScrollbarDrag(point, (e.Button & MouseButtons.Left) != 0)) return;
        if (UpdateScopePillDrag(point, (e.Button & MouseButtons.Left) != 0)) return;
        UpdateHoverAtLogicalPoint(point);
    }

    protected override void OnMouseUp(MouseEventArgs e)
    {
        base.OnMouseUp(e);
        if (e.Button != MouseButtons.Left) return;
        var point = new PointF(e.X / UiScale, e.Y / UiScale);
        if (_scrollbarDragging)
        {
            CompleteScrollbarInteraction(point);
            return;
        }
        if (_dragCandidateProviderId is null) return;
        CompleteScopePillInteraction(point);
    }

    protected override void OnMouseCaptureChanged(EventArgs e)
    {
        base.OnMouseCaptureChanged(e);
        if (_dragActive && !Capture) CancelScopePillDrag();
        if (_scrollbarDragging && !Capture) CancelScrollbarDrag();
    }

    protected override void OnMouseLeave(EventArgs e)
    {
        base.OnMouseLeave(e);
        if (_dragActive || _scrollbarDragging) return;
        UpdateHoverAtLogicalPoint(null);
    }
}
