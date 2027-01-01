package main

import (
	"database/sql"
	"fmt"
	"os"
	"path/filepath"
	"time"

	_ "modernc.org/sqlite"
)

type MessageDTO struct {
	ID        string    `json:"id"`
	Sender    string    `json:"sender"`
	Text      string    `json:"text"`
	Timestamp time.Time `json:"timestamp"`
	IsFromMe  bool      `json:"is_from_me"`
}

type ChatDTO struct {
	JID           string       `json:"jid"`
	Name          string       `json:"name"`
	IsGroup       bool         `json:"is_group"`
	IsMuted       bool         `json:"is_muted"`
	IsArchived    bool         `json:"is_archived"`
	UnreadCount   uint32       `json:"unread_count"`
	LastMessageAt time.Time    `json:"last_message_at"`
	Messages      []MessageDTO `json:"messages"`
}

type UnreadResponse struct {
	Connected    bool      `json:"connected"`
	DMs          []ChatDTO `json:"dms"`
	SilentGroups []ChatDTO `json:"silent_groups"`
	ActiveGroups []ChatDTO `json:"active_groups"`
}

type InboxStore struct {
	db *sql.DB
}

func OpenInboxStore(path string) (*InboxStore, error) {
	if path != ":memory:" {
		if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
			return nil, fmt.Errorf("create inbox db dir: %w", err)
		}
	}
	dsn := path
	if path != ":memory:" {
		dsn = fmt.Sprintf("file:%s?_pragma=busy_timeout(5000)&_pragma=journal_mode(WAL)", path)
	}
	db, err := sql.Open("sqlite", dsn)
	if err != nil {
		return nil, fmt.Errorf("open inbox sqlite: %w", err)
	}
	s := &InboxStore{db: db}
	if err := s.initSchema(); err != nil {
		_ = db.Close()
		return nil, err
	}
	return s, nil
}

func (s *InboxStore) Close() error {
	return s.db.Close()
}

func (s *InboxStore) initSchema() error {
	_, err := s.db.Exec(`
		CREATE TABLE IF NOT EXISTS chats (
			jid TEXT PRIMARY KEY,
			name TEXT NOT NULL,
			is_group INTEGER NOT NULL DEFAULT 0,
			is_muted INTEGER NOT NULL DEFAULT 0,
			mute_end_unix INTEGER NOT NULL DEFAULT 0,
			is_archived INTEGER NOT NULL DEFAULT 0,
			unread_count INTEGER NOT NULL DEFAULT 0,
			last_message_at INTEGER NOT NULL DEFAULT 0
		);
		CREATE TABLE IF NOT EXISTS messages (
			id TEXT NOT NULL,
			chat_jid TEXT NOT NULL,
			sender TEXT NOT NULL,
			text TEXT NOT NULL,
			ts INTEGER NOT NULL,
			is_from_me INTEGER NOT NULL DEFAULT 0,
			PRIMARY KEY (chat_jid, id)
		);
		CREATE INDEX IF NOT EXISTS idx_messages_chat_ts ON messages (chat_jid, ts DESC);
	`)
	return err
}

func (s *InboxStore) RecordIncomingMessage(
	chatJID string,
	chatName string,
	isGroup bool,
	isMuted bool,
	muteEndUnix int64,
	isArchived bool,
	msgID string,
	sender string,
	text string,
	ts time.Time,
	isFromMe bool,
	incrementUnread bool,
) error {
	unixTs := ts.UTC().Unix()
	inc := 0
	if incrementUnread && !isFromMe {
		inc = 1
	}

	tx, err := s.db.Begin()
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()

	_, err = tx.Exec(`
		INSERT INTO chats (jid, name, is_group, is_muted, mute_end_unix, is_archived, unread_count, last_message_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?)
		ON CONFLICT(jid) DO UPDATE SET
			name = CASE WHEN excluded.name != '' AND excluded.name != excluded.jid THEN excluded.name ELSE chats.name END,
			is_group = excluded.is_group,
			is_muted = CASE WHEN excluded.is_muted = 1 THEN 1 ELSE chats.is_muted END,
			mute_end_unix = CASE WHEN excluded.mute_end_unix != 0 THEN excluded.mute_end_unix ELSE chats.mute_end_unix END,
			is_archived = CASE WHEN excluded.is_archived = 1 THEN 1 ELSE chats.is_archived END,
			unread_count = CASE WHEN ? = 1 THEN chats.unread_count + 1 ELSE chats.unread_count END,
			last_message_at = MAX(chats.last_message_at, excluded.last_message_at)
	`, chatJID, chatName, boolToInt(isGroup), boolToInt(isMuted), muteEndUnix, boolToInt(isArchived), inc, unixTs, inc)
	if err != nil {
		return err
	}

	if text != "" && msgID != "" {
		_, err = tx.Exec(`
			INSERT OR IGNORE INTO messages (id, chat_jid, sender, text, ts, is_from_me)
			VALUES (?, ?, ?, ?, ?, ?)
		`, msgID, chatJID, sender, text, unixTs, boolToInt(isFromMe))
		if err != nil {
			return err
		}
	}

	return tx.Commit()
}

func (s *InboxStore) SyncConversation(
	chatJID string,
	chatName string,
	isGroup bool,
	isMuted bool,
	muteEndUnix int64,
	isArchived bool,
	unreadCount uint32,
	lastMsgUnix int64,
	msgs []MessageDTO,
) error {
	tx, err := s.db.Begin()
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()

	_, err = tx.Exec(`
		INSERT INTO chats (jid, name, is_group, is_muted, mute_end_unix, is_archived, unread_count, last_message_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?)
		ON CONFLICT(jid) DO UPDATE SET
			name = CASE WHEN excluded.name != '' THEN excluded.name ELSE chats.name END,
			is_group = excluded.is_group,
			is_muted = excluded.is_muted,
			mute_end_unix = excluded.mute_end_unix,
			is_archived = excluded.is_archived,
			unread_count = excluded.unread_count,
			last_message_at = MAX(chats.last_message_at, excluded.last_message_at)
	`, chatJID, chatName, boolToInt(isGroup), boolToInt(isMuted), muteEndUnix, boolToInt(isArchived), unreadCount, lastMsgUnix)
	if err != nil {
		return err
	}

	for _, m := range msgs {
		if m.Text == "" || m.ID == "" {
			continue
		}
		_, err = tx.Exec(`
			INSERT OR IGNORE INTO messages (id, chat_jid, sender, text, ts, is_from_me)
			VALUES (?, ?, ?, ?, ?, ?)
		`, m.ID, chatJID, m.Sender, m.Text, m.Timestamp.UTC().Unix(), boolToInt(m.IsFromMe))
		if err != nil {
			return err
		}
	}

	return tx.Commit()
}

func (s *InboxStore) SetMute(chatJID string, muted bool, muteEndUnix int64) error {
	_, err := s.db.Exec(`
		UPDATE chats SET is_muted = ?, mute_end_unix = ? WHERE jid = ?
	`, boolToInt(muted), muteEndUnix, chatJID)
	return err
}

func (s *InboxStore) SetArchived(chatJID string, archived bool) error {
	_, err := s.db.Exec(`UPDATE chats SET is_archived = ? WHERE jid = ?`, boolToInt(archived), chatJID)
	return err
}

func (s *InboxStore) SetUnreadCount(chatJID string, count uint32) error {
	_, err := s.db.Exec(`UPDATE chats SET unread_count = ? WHERE jid = ?`, count, chatJID)
	return err
}

func (s *InboxStore) ClearAllUnread() error {
	_, err := s.db.Exec(`UPDATE chats SET unread_count = 0`)
	return err
}

func (s *InboxStore) GetUnread(connected bool) (UnreadResponse, error) {
	resp := UnreadResponse{
		Connected:    connected,
		DMs:          []ChatDTO{},
		SilentGroups: []ChatDTO{},
		ActiveGroups: []ChatDTO{},
	}

	nowUnix := time.Now().UTC().Unix()
	rows, err := s.db.Query(`
		SELECT jid, name, is_group, is_muted, mute_end_unix, is_archived, unread_count, last_message_at
		FROM chats
		WHERE unread_count > 0
		ORDER BY last_message_at DESC
	`)
	if err != nil {
		return resp, err
	}
	defer rows.Close()

	var chats []ChatDTO
	for rows.Next() {
		var c ChatDTO
		var isGroupInt, isMutedInt, isArchInt int
		var muteEnd, lastUnix int64
		if err := rows.Scan(&c.JID, &c.Name, &isGroupInt, &isMutedInt, &muteEnd, &isArchInt, &c.UnreadCount, &lastUnix); err != nil {
			return resp, err
		}
		c.IsGroup = isGroupInt == 1
		c.IsArchived = isArchInt == 1
		c.IsMuted = isMutedInt == 1 && (muteEnd == -1 || muteEnd == 0 || muteEnd > nowUnix)
		c.LastMessageAt = time.Unix(lastUnix, 0).UTC()
		chats = append(chats, c)
	}
	if err := rows.Err(); err != nil {
		return resp, err
	}

	for i := range chats {
		msgs, err := s.recentMessages(chats[i].JID, 10)
		if err != nil {
			return resp, err
		}
		chats[i].Messages = msgs

		if !chats[i].IsGroup {
			resp.DMs = append(resp.DMs, chats[i])
		} else if chats[i].IsMuted || chats[i].IsArchived {
			resp.SilentGroups = append(resp.SilentGroups, chats[i])
		} else {
			resp.ActiveGroups = append(resp.ActiveGroups, chats[i])
		}
	}

	return resp, nil
}

func (s *InboxStore) recentMessages(chatJID string, limit int) ([]MessageDTO, error) {
	rows, err := s.db.Query(`
		SELECT id, sender, text, ts, is_from_me
		FROM messages
		WHERE chat_jid = ?
		ORDER BY ts DESC
		LIMIT ?
	`, chatJID, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []MessageDTO{}
	for rows.Next() {
		var m MessageDTO
		var tsUnix int64
		var fromMeInt int
		if err := rows.Scan(&m.ID, &m.Sender, &m.Text, &tsUnix, &fromMeInt); err != nil {
			return nil, err
		}
		m.Timestamp = time.Unix(tsUnix, 0).UTC()
		m.IsFromMe = fromMeInt == 1
		out = append(out, m)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}

	for l, r := 0, len(out)-1; l < r; l, r = l+1, r-1 {
		out[l], out[r] = out[r], out[l]
	}
	return out, nil
}

func boolToInt(v bool) int {
	if v {
		return 1
	}
	return 0
}
