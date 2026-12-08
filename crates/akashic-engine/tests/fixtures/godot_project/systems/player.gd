class_name Player extends CharacterBody2D

signal defeated

const HealthScript = preload("res://systems/health.gd")

enum State { IDLE, RUN, DEAD }

@export var speed: float = 200.0
var health: Health


func _ready() -> void:
	health = Health.new()
	health.died.connect(_on_died)


func take_hit(dmg: int) -> void:
	health.damage(dmg)
	GameState.record_hit(dmg)


func _on_died() -> void:
	emit_signal("defeated")


class Inventory extends RefCounted:
	var items: Array = []

	func add(item, count := 1):
		items.append(item)
