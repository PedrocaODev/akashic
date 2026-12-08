class_name Health
extends Node

signal health_changed(new_value: int)
signal died

const MAX_HEALTH := 100

var current: int = MAX_HEALTH


func damage(amount: int) -> void:
	current = max(current - amount, 0)
	health_changed.emit(current)
	if current == 0:
		died.emit()


func heal(amount: int) -> void:
	current = min(current + amount, MAX_HEALTH)
	health_changed.emit(current)
