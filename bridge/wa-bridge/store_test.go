package main

import (
	"testing"
	"time"
)

func TestInboxStoreCategorizesDMsSilentAndActiveGroups(t *testing.T) {
	store, err := OpenInboxStore(":memory:")
	if err != nil {
		t.Fatalf("open store: %v", err)
	}
	defer store.Close()

	now := time.Now().UTC()

	if err := store.RecordIncomingMessage(
		"919999999999@s.whatsapp.net", "Rahul", false, false, 0, false,
		"m1", "Rahul", "Meet at 4:30 PM", now, false, true,
	); err != nil {
		t.Fatalf("dm insert: %v", err)
	}

	if err := store.RecordIncomingMessage(
		"120363000001@g.us", "College Updates", true, true, -1, false,
		"m2", "Aman", "Tomorrow 11 AM viva", now.Add(time.Minute), false, true,
	); err != nil {
		t.Fatalf("silent group insert: %v", err)
	}

	if err := store.RecordIncomingMessage(
		"120363000002@g.us", "Project Team", true, false, 0, false,
		"m3", "Priya", "PR merged", now.Add(2*time.Minute), false, true,
	); err != nil {
		t.Fatalf("active group insert: %v", err)
	}

	res, err := store.GetUnread(true)
	if err != nil {
		t.Fatalf("get unread: %v", err)
	}
	if len(res.DMs) != 1 || res.DMs[0].Name != "Rahul" {
		t.Fatalf("unexpected DMs: %+v", res.DMs)
	}
	if len(res.SilentGroups) != 1 || res.SilentGroups[0].Name != "College Updates" {
		t.Fatalf("unexpected silent groups: %+v", res.SilentGroups)
	}
	if len(res.ActiveGroups) != 1 || res.ActiveGroups[0].Name != "Project Team" {
		t.Fatalf("unexpected active groups: %+v", res.ActiveGroups)
	}

	if err := store.SetUnreadCount("919999999999@s.whatsapp.net", 0); err != nil {
		t.Fatalf("clear dm: %v", err)
	}
	res2, err := store.GetUnread(true)
	if err != nil {
		t.Fatalf("get unread 2: %v", err)
	}
	if len(res2.DMs) != 0 {
		t.Fatalf("expected 0 unread DMs after mark read, got %d", len(res2.DMs))
	}
}
